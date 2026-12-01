//! Block textures on the GPU: the 2D array image the chunk pipeline samples (decision 0013,
//! section "Textures"; the descriptor sets that point at it are in `chunk_sets`).
//!
//! [`TextureArray`] is one device-local `R8G8B8A8_UNORM` image with optimal tiling, filled
//! once through a host-visible staging buffer, every mip level at once (the chain is built
//! on the CPU by [`MipChain`]).

use ash::vk;

use super::buffer::Buffer;
use super::gpu::Gpu;
use super::memory;
use super::one_time::OneTimeCommands;
use crate::RenderError;
use crate::TextureLayers;
use crate::mipmap::{MipChain, MipLevel, mip_level_count};

/// The image format: 8-bit RGBA used as stored. Vulkan 1.0 requires every device to support
/// it for sampling with optimal tiling and linear filtering; the sampler's `LINEAR` mip mode
/// needs the latter (`SAMPLED_IMAGE_FILTER_LINEAR`), so no capability check is required.
const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

/// The whole color image: every layer of every mip level.
fn color_range(layer_count: u32, mip_levels: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: mip_levels,
        base_array_layer: 0,
        layer_count,
    }
}

/// A 2D array image of block textures in device-local memory, with its view, ready to sample.
pub struct TextureArray {
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

impl TextureArray {
    /// Validates `textures` against this GPU's limits, builds the mip chain, creates the
    /// image and uploads every level. Returns once the GPU has finished the copy (it waits
    /// on a fence) and the image is in the shader-read layout.
    ///
    /// # Errors
    /// [`RenderError::InvalidTextures`] before anything is allocated on the GPU if the data
    /// does not pass [`TextureLayers::validate`] or the chain does not fit into memory;
    /// another error if the GPU cannot allocate or copy.
    pub fn upload(gpu: &Gpu, textures: &TextureLayers<'_>) -> Result<Self, RenderError> {
        textures.validate(gpu.texture_limits())?;
        let chain = MipChain::build(textures)?;
        let staging = Buffer::with_data(gpu, vk::BufferUsageFlags::TRANSFER_SRC, chain.pixels())?;
        let array = Self::new(gpu, textures.size, textures.layer_count)?;
        let commands = OneTimeCommands::begin(gpu)?;
        // SAFETY: the command buffer is recording. The staging buffer holds exactly the
        // chain's pixels, built for this size and layer count, and the image was just
        // created with that size, layer count and `mip_level_count(size)` levels, the
        // chain's level count. Both are handed to `submit_and_wait`, which gives them back
        // only once the GPU finished and leaks them if nothing proves that.
        unsafe {
            array.record_upload(
                commands.command_buffer(),
                &staging,
                chain.levels(),
                textures.layer_count,
            );
        }
        let (array, staging) = commands.submit_and_wait((array, staging))?;
        // The fence wait proved the copy finished, so the staging buffer can go.
        drop(staging);
        Ok(array)
    }

    /// Creates an empty image of `layer_count` layers of `size` pixels with a full mip
    /// chain, its memory and view.
    fn new(gpu: &Gpu, size: u32, layer_count: u32) -> Result<Self, RenderError> {
        let device = gpu.device();
        // Start with null handles: if a later call fails, `Drop` destroys whatever
        // was created so far (destroying or freeing a null handle is a no-op).
        let mut array = Self {
            device: device.clone(),
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
        };
        let info = image_info(size, layer_count);
        // SAFETY: the device is alive and `info` outlives the call. The format supports
        // sampling with optimal tiling on every device; size and layer count were validated
        // against the device's `maxImageDimension2D` and `maxImageArrayLayers`, and
        // `log2(size) + 1` levels is the full chain every image of that size may have.
        array.image = unsafe { device.create_image(&info, None)? };
        // SAFETY: the image was just created from this device.
        let requirements = unsafe { device.get_image_memory_requirements(array.image) };
        array.memory = memory::allocate(
            device,
            gpu.memory_properties(),
            requirements,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )?;
        // SAFETY: the memory was allocated for this image's requirements and is unbound.
        unsafe { device.bind_image_memory(array.image, array.memory, 0)? };
        let view_info = vk::ImageViewCreateInfo::default()
            .image(array.image)
            .view_type(vk::ImageViewType::TYPE_2D_ARRAY)
            .format(FORMAT)
            .subresource_range(color_range(layer_count, mip_level_count(size)));
        // SAFETY: the image is alive, bound to memory, created with `FORMAT`, `layer_count`
        // layers and `mip_level_count(size)` levels, which the view covers exactly.
        array.view = unsafe { device.create_image_view(&view_info, None)? };
        Ok(array)
    }

    /// The view the descriptor set points at.
    pub fn view(&self) -> vk::ImageView {
        self.view
    }

    /// Records the move to the transfer layout, the copy of every level and layer and the
    /// move to the shader-read layout.
    ///
    /// # Safety
    /// `command_buffer` must be recording, outside a render pass. `staging` must hold a mip
    /// chain laid out as `levels` describe (see [`MipChain`]) with `layer_count` layers;
    /// levels and layer count must be those this image was created with, and buffer and
    /// image must stay alive until the GPU finished the commands.
    unsafe fn record_upload(
        &self,
        command_buffer: vk::CommandBuffer,
        staging: &Buffer,
        levels: &[MipLevel],
        layer_count: u32,
    ) {
        // `levels` has at most `mip_level_count(MAX_SIZE)` entries, far below `u32::MAX`.
        let range = color_range(layer_count, levels.len() as u32);
        // The previous contents do not matter (UNDEFINED): the copy overwrites everything.
        let to_transfer = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(self.image)
            .subresource_range(range);
        // The copy must be visible to every later fragment shader read, also in the frames
        // submitted after this upload: a barrier covers all later commands on the queue.
        let to_shader = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(self.image)
            .subresource_range(range);
        let copies = copy_regions(levels, layer_count);
        // SAFETY: the caller guarantees the recording state, the sizes and the lifetimes.
        // The image was created with TRANSFER_DST and SAMPLED usage, the buffer with
        // TRANSFER_SRC. Each region reads one level's `layer_count * side * side * 4` bytes
        // from that level's offset (tightly packed, layer after layer), so the regions
        // cover the buffer exactly and write disjoint subresources. Every offset is a
        // multiple of 4, the texel size, as the format requires. Both barriers cover every
        // level and layer. Host writes to the staging memory are made visible by the
        // submission itself.
        unsafe {
            self.device.cmd_pipeline_barrier(
                command_buffer,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_transfer],
            );
            self.device.cmd_copy_buffer_to_image(
                command_buffer,
                staging.handle(),
                self.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &copies,
            );
            self.device.cmd_pipeline_barrier(
                command_buffer,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_shader],
            );
        }
    }
}

impl Drop for TextureArray {
    fn drop(&mut self) {
        // SAFETY: the renderer drops an array only when no GPU work can use it: after the
        // device went idle (on replacement and when the renderer is dropped), or when its
        // upload failed before the submit or with the work proven finished (otherwise
        // `OneTimeCommands::submit_and_wait` leaks it). The view goes before the image, the
        // image before its memory. Null handles are ignored.
        unsafe {
            self.device.destroy_image_view(self.view, None);
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

/// A single-sample 2D array image with a full mip chain to copy into and sample from.
fn image_info(size: u32, layer_count: u32) -> vk::ImageCreateInfo<'static> {
    vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(FORMAT)
        .extent(vk::Extent3D {
            width: size,
            height: size,
            depth: 1,
        })
        .mip_levels(mip_level_count(size))
        .array_layers(layer_count)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
}

/// One region per mip level, each copying every layer of that level from the tightly packed
/// chain: a zero row length and image height mean "as wide and high as the level", and the
/// layers follow each other. A region spans all layers, so no level needs one per layer.
fn copy_regions(levels: &[MipLevel], layer_count: u32) -> Vec<vk::BufferImageCopy> {
    (0..)
        .zip(levels)
        .map(|(mip_level, level)| vk::BufferImageCopy {
            // Lossless: `usize` fits the 64-bit `DeviceSize`.
            buffer_offset: level.offset as vk::DeviceSize,
            buffer_row_length: 0,
            buffer_image_height: 0,
            image_subresource: vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level,
                base_array_layer: 0,
                layer_count,
            },
            image_offset: vk::Offset3D { x: 0, y: 0, z: 0 },
            image_extent: vk::Extent3D {
                width: level.size,
                height: level.size,
                depth: 1,
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_is_a_sampled_rgba8_array() {
        let info = image_info(16, 3);
        assert_eq!(info.format, vk::Format::R8G8B8A8_UNORM);
        assert_eq!((info.extent.width, info.extent.height), (16, 16));
        assert_eq!((info.array_layers, info.mip_levels), (3, 5));
        assert!(info.usage.contains(vk::ImageUsageFlags::SAMPLED));
        assert_eq!(info.tiling, vk::ImageTiling::OPTIMAL);
    }

    #[test]
    fn one_copy_per_level_covers_every_layer_from_its_offset() {
        let pixels = vec![0; 4 * 4 * 5 * TextureLayers::BYTES_PER_TEXEL];
        let textures = TextureLayers {
            size: 4,
            layer_count: 5,
            pixels: &pixels,
        };
        let chain = MipChain::build(&textures).expect("valid test textures");
        let copies = copy_regions(chain.levels(), 5);
        let seen: Vec<(u32, u64, u32)> = copies
            .iter()
            .map(|copy| {
                assert_eq!(copy.image_subresource.layer_count, 5);
                assert_eq!(copy.image_extent.width, copy.image_extent.height);
                assert_eq!((copy.buffer_row_length, copy.buffer_image_height), (0, 0));
                let level = copy.image_subresource.mip_level;
                (level, copy.buffer_offset, copy.image_extent.width)
            })
            .collect();
        // Level offsets: 0, then 4 * 4 * 5 * 4 = 320, then 320 + 2 * 2 * 5 * 4 = 400.
        assert_eq!(seen, [(0, 0, 4), (1, 320, 2), (2, 400, 1)]);
    }
}
