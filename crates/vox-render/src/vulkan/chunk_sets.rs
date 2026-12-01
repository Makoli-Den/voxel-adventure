//! The chunk pipeline's descriptor sets (decision 0013, "Descriptors"; decision 0018): one per
//! frame in flight, each with the block textures and their sampler, the mesh pool and that
//! frame's per-draw entries.
//!
//! The textures and the pool are the same in every set; only the entries differ, so a frame
//! slot can rewrite its own entries while the other slot's frame still reads its own.

use ash::vk;

use super::frames::FRAMES_IN_FLIGHT;
use super::interface;
use crate::RenderError;
use crate::interface::PipelineInterface;
use crate::interface::chunk::{
    BLOCK_SAMPLER_BINDING, BLOCK_TEXTURES_BINDING, DRAWS_BINDING, QUADS_BINDING,
};

/// The storage buffers the sets point at, written once when the sets are made.
pub struct SetBuffers<'a> {
    /// The mesh pool, bound whole.
    pub pool: vk::Buffer,
    /// Per frame slot: the buffer whose first `entries_bytes` bytes are that slot's entries.
    pub draws: &'a [vk::Buffer; FRAMES_IN_FLIGHT],
    /// Bytes of the entries region at the start of each draws buffer.
    pub entries_bytes: vk::DeviceSize,
}

/// The descriptor sets the chunk pipeline reads through, with their layout, their pool and the
/// sampler bound in them.
pub struct ChunkSets {
    device: ash::Device,
    layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    sets: [vk::DescriptorSet; FRAMES_IN_FLIGHT],
    sampler: vk::Sampler,
}

impl ChunkSets {
    /// Creates the layout from `interface` (the chunk pipeline's), one set per frame slot and
    /// the sampler, and writes the sampler and `buffers` into the sets. The image binding stays
    /// empty until [`Self::point_at`]; the sets must not be bound before that.
    pub fn new(
        device: &ash::Device,
        interface: &PipelineInterface,
        buffers: &SetBuffers<'_>,
    ) -> Result<Self, RenderError> {
        // Null handles until created: `Drop` destroys whatever exists if a step fails.
        let mut sets = Self {
            device: device.clone(),
            layout: vk::DescriptorSetLayout::null(),
            pool: vk::DescriptorPool::null(),
            sets: [vk::DescriptorSet::null(); FRAMES_IN_FLIGHT],
            sampler: vk::Sampler::null(),
        };
        let bindings = interface::descriptor_set_bindings(interface.resources);
        let layout_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        // SAFETY: the device is alive and the create info with its array outlives the call.
        // The bindings are distinct (pinned by a test of the interface).
        sets.layout = unsafe { device.create_descriptor_set_layout(&layout_info, None)? };
        // One descriptor of each binding's type per set: exactly what the sets need.
        let pool_sizes: Vec<vk::DescriptorPoolSize> = bindings
            .iter()
            .map(|binding| vk::DescriptorPoolSize {
                ty: binding.descriptor_type,
                descriptor_count: binding.descriptor_count * FRAMES_IN_FLIGHT as u32,
            })
            .collect();
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(FRAMES_IN_FLIGHT as u32)
            .pool_sizes(&pool_sizes);
        // SAFETY: the device is alive and the create info with its array outlives the call.
        sets.pool = unsafe { device.create_descriptor_pool(&pool_info, None)? };
        let layouts = [sets.layout; FRAMES_IN_FLIGHT];
        let allocate_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(sets.pool)
            .set_layouts(&layouts);
        // SAFETY: pool and layout belong to this device; the pool has room for these sets.
        let allocated = unsafe { device.allocate_descriptor_sets(&allocate_info)? };
        sets.sets = allocated.try_into().map_err(|_| {
            RenderError::Unsupported("the driver returned the wrong number of descriptor sets")
        })?;
        // SAFETY: the device is alive and the create info outlives the call. No optional
        // feature is used (no anisotropy, no comparison).
        sets.sampler = unsafe { device.create_sampler(&sampler_info(), None)? };
        // SAFETY: the sets were just allocated and never bound.
        unsafe { sets.write_fixed(buffers) };
        Ok(sets)
    }

    /// The block sampler bound in the sets; a shader pack's set 1 binds it too.
    pub fn sampler(&self) -> vk::Sampler {
        self.sampler
    }

    /// The layout of the sets, for the chunk pipeline's layout.
    pub fn layout(&self) -> vk::DescriptorSetLayout {
        self.layout
    }

    /// The set the frame in slot `slot` binds.
    pub fn set(&self, slot: usize) -> vk::DescriptorSet {
        self.sets[slot]
    }

    /// Points the image binding of every set at `view`.
    ///
    /// # Safety
    /// No pending or recorded-but-unsubmitted command buffer may use the sets (the device is
    /// idle, or the sets were never bound). `view` must be a 2D array view in the
    /// shader-read-only layout and stay alive for as long as the sets are bound in any
    /// submitted frame.
    pub unsafe fn point_at(&self, view: vk::ImageView) {
        let image_info = [vk::DescriptorImageInfo {
            sampler: vk::Sampler::null(),
            image_view: view,
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }];
        let writes = self.sets.map(|set| {
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(BLOCK_TEXTURES_BINDING)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(&image_info)
        });
        // SAFETY: the caller guarantees the sets are unused and the view valid. The binding
        // was declared SAMPLED_IMAGE by the layout the sets were allocated with.
        unsafe { self.device.update_descriptor_sets(&writes, &[]) };
    }

    /// Writes the sampler and the storage buffers into every set. Done once: they never change.
    ///
    /// # Safety
    /// The sets must never have been bound. The buffers must have STORAGE_BUFFER usage, the
    /// pool must be at most `maxStorageBufferRange` (128 MiB on every device) and each draws
    /// buffer at least `entries_bytes` long; all must outlive every frame that binds the sets.
    unsafe fn write_fixed(&self, buffers: &SetBuffers<'_>) {
        let sampler_info = [vk::DescriptorImageInfo {
            sampler: self.sampler,
            image_view: vk::ImageView::null(),
            image_layout: vk::ImageLayout::UNDEFINED,
        }];
        let pool_info = [vk::DescriptorBufferInfo {
            buffer: buffers.pool,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];
        let entries_info = buffers.draws.map(|buffer| {
            [vk::DescriptorBufferInfo {
                buffer,
                offset: 0,
                range: buffers.entries_bytes,
            }]
        });
        let mut writes = Vec::new();
        for (set, entries) in self.sets.iter().zip(&entries_info) {
            let write = vk::WriteDescriptorSet::default().dst_set(*set);
            writes.push(
                write
                    .dst_binding(BLOCK_SAMPLER_BINDING)
                    .descriptor_type(vk::DescriptorType::SAMPLER)
                    .image_info(&sampler_info),
            );
            writes.push(
                write
                    .dst_binding(QUADS_BINDING)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&pool_info),
            );
            writes.push(
                write
                    .dst_binding(DRAWS_BINDING)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(entries),
            );
        }
        // SAFETY: the caller guarantees the sets are unused and the buffers fit; the sampler is
        // alive. Each binding was declared with the written type by the sets' layout. Offsets
        // are 0, a multiple of every `minStorageBufferOffsetAlignment`.
        unsafe { self.device.update_descriptor_sets(&writes, &[]) };
    }
}

impl Drop for ChunkSets {
    fn drop(&mut self) {
        // SAFETY: the renderer drops this after the device went idle and after the
        // pipelines whose layout names the set layout. Destroying the pool frees the sets.
        // Null handles are ignored.
        unsafe {
            self.device.destroy_sampler(self.sampler, None);
            self.device.destroy_descriptor_pool(self.pool, None);
            self.device.destroy_descriptor_set_layout(self.layout, None);
        }
    }
}

/// Pixel-art sampling with mipmaps, the tile repeated across a greedy quad spanning several
/// blocks. Within a level the filter is `NEAREST` both ways, so near faces keep sharp
/// texels. Between the two levels nearest the pixel size the mode is `LINEAR`: the GPU
/// blends them, so no visible line marks where one level hands over to the next. The LOD is
/// not clamped (`LOD_CLAMP_NONE`): the view's level count limits it, so the one sampler
/// fits arrays of every tile size. No anisotropy (an optional device feature).
fn sampler_info() -> vk::SamplerCreateInfo<'static> {
    vk::SamplerCreateInfo::default()
        .mag_filter(vk::Filter::NEAREST)
        .min_filter(vk::Filter::NEAREST)
        .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
        .address_mode_u(vk::SamplerAddressMode::REPEAT)
        .address_mode_v(vk::SamplerAddressMode::REPEAT)
        .address_mode_w(vk::SamplerAddressMode::REPEAT)
        .anisotropy_enable(false)
        .compare_enable(false)
        .min_lod(0.0)
        .max_lod(vk::LOD_CLAMP_NONE)
        .unnormalized_coordinates(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextureLayers;
    use crate::mipmap::mip_level_count;

    #[test]
    fn the_sampler_repeats_and_keeps_pixels_sharp() {
        let info = sampler_info();
        assert_eq!(info.mag_filter, vk::Filter::NEAREST);
        assert_eq!(info.min_filter, vk::Filter::NEAREST);
        assert_eq!(info.mipmap_mode, vk::SamplerMipmapMode::LINEAR);
        assert_eq!(info.address_mode_u, vk::SamplerAddressMode::REPEAT);
        assert_eq!(info.address_mode_v, vk::SamplerAddressMode::REPEAT);
        assert_eq!(info.anisotropy_enable, vk::FALSE);
    }

    #[test]
    fn the_sampler_reaches_the_smallest_level_of_the_largest_tile() {
        let info = sampler_info();
        assert_eq!(info.min_lod, 0.0);
        let last_level = mip_level_count(TextureLayers::MAX_SIZE) - 1;
        assert!(info.max_lod >= last_level as f32);
    }
}
