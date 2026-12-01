//! GPU buffers in host-visible memory: filled once ([`Buffer`]) or written again and again
//! through a mapping kept for their whole life ([`MappedBuffer`]).

use std::ptr::NonNull;

use ash::vk;

use super::gpu::Gpu;
use super::memory;
use crate::RenderError;

/// A buffer with its own memory, filled with data at creation.
///
/// The memory is host-visible and host-coherent, so the CPU writes it directly and
/// no transfer commands are needed. On discrete GPUs the shaders then read over the bus. A
/// staging copy into device-local memory comes later, once a benchmark shows the cost
/// (decision 0018).
pub struct Buffer {
    device: ash::Device,
    handle: vk::Buffer,
    memory: vk::DeviceMemory,
}

impl Buffer {
    /// Creates a buffer for `usage` holding a copy of `data`.
    ///
    /// Empty `data` is an error: Vulkan forbids buffers of zero bytes.
    pub fn with_data(
        gpu: &Gpu,
        usage: vk::BufferUsageFlags,
        data: &[u8],
    ) -> Result<Self, RenderError> {
        let buffer = Self::new(gpu, usage, buffer_size(data)?)?;
        buffer.fill(data)?;
        Ok(buffer)
    }

    /// Creates an unfilled buffer of `size` bytes (not zero) for `usage`, bound to its own
    /// host-visible, host-coherent memory.
    fn new(
        gpu: &Gpu,
        usage: vk::BufferUsageFlags,
        size: vk::DeviceSize,
    ) -> Result<Self, RenderError> {
        let device = gpu.device();
        // Start with null handles: if a later call fails, `Drop` destroys whatever
        // was created so far (destroying or freeing a null handle is a no-op).
        let mut buffer = Self {
            device: device.clone(),
            handle: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
        };
        let info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: the device is alive and `info` outlives the call. `size` is not zero: the
        // callers pass `buffer_size` of data or a non-zero constant.
        buffer.handle = unsafe { device.create_buffer(&info, None)? };
        // SAFETY: the buffer was just created from this device.
        let requirements = unsafe { device.get_buffer_memory_requirements(buffer.handle) };
        let wanted = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        buffer.memory = memory::allocate(device, gpu.memory_properties(), requirements, wanted)?;
        // SAFETY: the memory was allocated for this buffer's requirements and is unbound.
        unsafe { device.bind_buffer_memory(buffer.handle, buffer.memory, 0)? };
        Ok(buffer)
    }

    /// The raw buffer handle.
    pub fn handle(&self) -> vk::Buffer {
        self.handle
    }

    /// Copies `data` to the start of the buffer's memory.
    fn fill(&self, data: &[u8]) -> Result<(), RenderError> {
        // SAFETY: the memory is host-visible, not mapped yet, and the GPU does not use
        // it (the buffer was just created). The mapped range covers the whole allocation,
        // which is at least as large as the buffer, which is `data.len()` bytes.
        unsafe {
            let mapped = self.device.map_memory(
                self.memory,
                0,
                vk::WHOLE_SIZE,
                vk::MemoryMapFlags::empty(),
            )?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), mapped.cast::<u8>(), data.len());
            // Host-coherent memory needs no flush; unmapping makes the copy final.
            self.device.unmap_memory(self.memory);
        }
        Ok(())
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: the renderer drops a buffer only when no submitted work can still read
        // it: either after waiting for the device to go idle (the mesh pool, the index and
        // draw buffers when the renderer is dropped), or, for replaced overlays, once the
        // fences show that every frame that could use it has finished
        // (see `retired.rs`), or, for a texture staging buffer, after the fence of its
        // one-time upload or a device wait proved the copy finished (if neither did, the
        // buffer is leaked, never dropped).
        // The buffer goes before its memory. Null handles are ignored.
        unsafe {
            self.device.destroy_buffer(self.handle, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

/// A buffer whose memory stays mapped for its whole life, so the CPU writes into it every
/// frame without a map call: the mesh pool and the per-frame draw buffers (decision 0018).
pub struct MappedBuffer {
    // Dropped after nothing can use the pointer any more; freeing the memory unmaps it.
    buffer: Buffer,
    mapped: NonNull<u8>,
    size: usize,
}

impl MappedBuffer {
    /// Creates a buffer of `size` bytes (not zero) for `usage` and maps all of it.
    pub fn new(gpu: &Gpu, usage: vk::BufferUsageFlags, size: usize) -> Result<Self, RenderError> {
        // Lossless: `usize` is at most 64 bits on every supported target.
        let buffer = Buffer::new(gpu, usage, size as vk::DeviceSize)?;
        // SAFETY: the memory is host-visible and not mapped yet; nothing uses it. The mapped
        // range covers the whole allocation, at least `size` bytes.
        let pointer = unsafe {
            buffer.device.map_memory(
                buffer.memory,
                0,
                vk::WHOLE_SIZE,
                vk::MemoryMapFlags::empty(),
            )?
        };
        let mapped = NonNull::new(pointer.cast::<u8>())
            .ok_or(RenderError::Unsupported("the driver mapped memory at null"))?;
        Ok(Self {
            buffer,
            mapped,
            size,
        })
    }

    /// The raw buffer handle.
    pub fn handle(&self) -> vk::Buffer {
        self.buffer.handle()
    }

    /// The bytes `offset..offset + len` of the buffer, to write into. Writes reach the GPU
    /// without a flush (host-coherent memory) and are visible to every later submission.
    ///
    /// # Panics
    /// If the range does not lie inside the buffer: callers compute it from their own
    /// constants, so that is a programming error.
    ///
    /// # Safety
    /// No GPU work that is pending, or recorded and still to be submitted, may read or write
    /// these bytes while the returned slice lives (for example: a frame slot's region after
    /// waiting on its fence, or a pool range no frame in flight can read).
    pub unsafe fn bytes_mut(&mut self, offset: usize, len: usize) -> &mut [u8] {
        let end = offset.checked_add(len);
        assert!(
            end.is_some_and(|end| end <= self.size),
            "range {offset}+{len} outside a mapped buffer of {} bytes",
            self.size
        );
        // SAFETY: the range lies inside the mapping (checked above), which lives as long as
        // `self`; `&mut self` rules out a second slice from this buffer, and the caller rules
        // out the GPU.
        unsafe { std::slice::from_raw_parts_mut(self.mapped.as_ptr().add(offset), len) }
    }
}

/// The size of a buffer holding `data`, or an error for empty data.
fn buffer_size(data: &[u8]) -> Result<vk::DeviceSize, RenderError> {
    if data.is_empty() {
        return Err(RenderError::Unsupported("a GPU buffer of zero bytes"));
    }
    Ok(data.len() as vk::DeviceSize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_data_is_rejected() {
        assert!(matches!(buffer_size(&[]), Err(RenderError::Unsupported(_))));
    }

    #[test]
    fn size_is_the_data_length() {
        assert_eq!(buffer_size(&[1, 2, 3]).unwrap(), 3);
    }
}
