//! The per-frame draw buffers (decision 0018, point 3): for each frame slot, one mapped buffer
//! holding the frame's per-draw origins (the vertex shader's `Draws` storage buffer) followed
//! by its indirect commands. The CPU rewrites a slot's buffer after waiting on the slot's
//! fence, so the other slot's frame keeps reading its own.

use ash::vk;

use super::buffer::MappedBuffer;
use super::frames::FRAMES_IN_FLIGHT;
use super::gpu::Gpu;
use crate::RenderError;
use crate::draw_list::{DRAW_COMMAND_BYTES, DRAW_ORIGIN_BYTES, DrawList, MAX_DRAWS};

/// Bytes of the origins region at the start of a slot's buffer: room for every draw.
pub const ORIGINS_BYTES: usize = MAX_DRAWS * DRAW_ORIGIN_BYTES;

/// Where the commands start in a slot's buffer, right after the origins; a multiple of 4 as
/// indirect draws require.
pub const COMMANDS_OFFSET: usize = ORIGINS_BYTES;

/// Bytes of a slot's buffer: the origins and the commands of every draw.
const SLOT_BYTES: usize = COMMANDS_OFFSET + MAX_DRAWS * DRAW_COMMAND_BYTES;

const _: () = assert!(COMMANDS_OFFSET % size_of::<u32>() == 0);

/// One draw buffer per frame slot.
pub struct DrawBuffers {
    /// Indexed by frame slot.
    buffers: Vec<MappedBuffer>,
}

impl DrawBuffers {
    /// Creates and maps the buffers of every slot.
    pub fn new(gpu: &Gpu) -> Result<Self, RenderError> {
        let usage = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::INDIRECT_BUFFER;
        let buffers = (0..FRAMES_IN_FLIGHT)
            .map(|_| MappedBuffer::new(gpu, usage, SLOT_BYTES))
            .collect::<Result<_, _>>()?;
        Ok(Self { buffers })
    }

    /// The buffer of every slot, in slot order.
    pub fn handles(&self) -> [vk::Buffer; FRAMES_IN_FLIGHT] {
        std::array::from_fn(|slot| self.handle(slot))
    }

    /// The buffer of slot `slot`.
    pub fn handle(&self, slot: usize) -> vk::Buffer {
        self.buffers[slot].handle()
    }

    /// Writes the origins and the commands of `list` into the buffer of slot `slot`.
    ///
    /// # Safety
    /// The last frame submitted in slot `slot` must have finished (its fence was waited on),
    /// and no recorded command buffer still to be submitted may read the buffer.
    // HOT PATH: once per frame; two linear writes of at most a megabyte, usually a few
    // kilobytes.
    pub unsafe fn write(&mut self, slot: usize, list: &DrawList) {
        let count = list.commands().len();
        let buffer = &mut self.buffers[slot];
        // SAFETY: forwarded from the caller: no GPU work reads the slot's buffer. The ranges
        // lie inside it because a list holds at most `MAX_DRAWS` draws.
        unsafe {
            list.write_origins(buffer.bytes_mut(0, count * DRAW_ORIGIN_BYTES));
            list.write_commands(buffer.bytes_mut(COMMANDS_OFFSET, count * DRAW_COMMAND_BYTES));
        }
    }
}
