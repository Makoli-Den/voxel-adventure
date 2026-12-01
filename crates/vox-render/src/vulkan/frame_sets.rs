//! The descriptor sets of set 1, the engine inputs of shader-pack stages (decision 0021,
//! point 3): per frame slot one set for the mesh, shadow, sky and additive stages and one per
//! post pass (each with its own `previous`), the per-slot `Frame` uniform buffers and the two
//! samplers.
//!
//! The sets of a slot differ only in `previous`; the slots differ only in their `Frame`
//! buffer, so a slot rewrites its own `Frame` while the other slot's frame reads its own.

use ash::vk;

use super::buffer::MappedBuffer;
use super::frames::FRAMES_IN_FLIGHT;
use super::gpu::Gpu;
use super::interface;
use crate::RenderError;
use crate::frame_uniform::FRAME_BYTES;
use crate::interface::pack::{
    BLOCK_SAMPLER_BINDING, BLOCK_TEXTURES_BINDING, FRAME_BINDING, FRAME_SET_RESOURCES,
    LINEAR_CLAMP_BINDING, PREVIOUS_BINDING, SCENE_COLOR_BINDING, SCENE_DEPTH_BINDING,
    SHADOW_COMPARE_BINDING, SHADOW_MAP_BINDING,
};

/// The images and the sampler the sets point at, besides their own buffers and samplers.
pub struct SetViews<'a> {
    /// The shadow map (or the 1x1 "all lit" map), in the shader-read layout.
    pub shadow_map: vk::ImageView,
    /// The block textures and their sampler, the chunk set's.
    pub block_textures: vk::ImageView,
    pub block_sampler: vk::Sampler,
    /// With post passes: the scene image and per post pass its `previous`, both in the
    /// shader-read layout.
    pub scene_color: Option<vk::ImageView>,
    pub previous: &'a [vk::ImageView],
    /// The depth-only view of the depth buffer in the read-only depth layout, when a post pass
    /// reads it.
    pub scene_depth: Option<vk::ImageView>,
}

/// Set 1's layout, sets, `Frame` buffers and samplers.
pub struct FrameSets {
    device: ash::Device,
    layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    /// Index 0: the set of every stage but post; index `1 + i`: post pass `i`. Each per slot.
    sets: Vec<[vk::DescriptorSet; FRAMES_IN_FLIGHT]>,
    linear_clamp: vk::Sampler,
    shadow_compare: vk::Sampler,
    /// Per slot: the `Frame` block, rewritten every frame.
    frames: Vec<MappedBuffer>,
}

impl FrameSets {
    /// Creates the layout, the sets for `post_passes` post passes, the `Frame` buffers and the
    /// samplers; `shadow_filter` filters the comparison (`LINEAR` only where the shadow map's
    /// format allows it). The images are written by [`Self::point_at`]; the sets must not be
    /// bound before that.
    pub fn new(
        gpu: &Gpu,
        post_passes: usize,
        shadow_filter: vk::Filter,
    ) -> Result<Self, RenderError> {
        let device = gpu.device();
        // Null handles until created: `Drop` destroys whatever exists if a step fails.
        let mut sets = Self {
            device: device.clone(),
            layout: vk::DescriptorSetLayout::null(),
            pool: vk::DescriptorPool::null(),
            sets: Vec::new(),
            linear_clamp: vk::Sampler::null(),
            shadow_compare: vk::Sampler::null(),
            frames: Vec::new(),
        };
        let bindings = interface::descriptor_set_bindings(&FRAME_SET_RESOURCES);
        let layout_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        // SAFETY: the device is alive and the create info with its array outlives the call.
        // The bindings are distinct (pinned by a test of the interface).
        sets.layout = unsafe { device.create_descriptor_set_layout(&layout_info, None)? };
        let set_groups = 1 + post_passes;
        // Lossless: at most 9 groups of `FRAMES_IN_FLIGHT` sets.
        let set_count = (set_groups * FRAMES_IN_FLIGHT) as u32;
        let pool_sizes: Vec<vk::DescriptorPoolSize> = bindings
            .iter()
            .map(|binding| vk::DescriptorPoolSize {
                ty: binding.descriptor_type,
                descriptor_count: binding.descriptor_count * set_count,
            })
            .collect();
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(set_count)
            .pool_sizes(&pool_sizes);
        // SAFETY: the device is alive and the create info with its array outlives the call.
        sets.pool = unsafe { device.create_descriptor_pool(&pool_info, None)? };
        for _ in 0..set_groups {
            let layouts = [sets.layout; FRAMES_IN_FLIGHT];
            let allocate_info = vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(sets.pool)
                .set_layouts(&layouts);
            // SAFETY: pool and layout belong to this device; the pool has room for every set.
            let allocated = unsafe { device.allocate_descriptor_sets(&allocate_info)? };
            sets.sets.push(allocated.try_into().map_err(|_| {
                RenderError::Unsupported("the driver returned the wrong number of descriptor sets")
            })?);
        }
        // SAFETY: the device is alive and the create infos outlive the calls. No optional
        // feature is used (no anisotropy); comparison and border colours are core.
        unsafe {
            sets.linear_clamp = device.create_sampler(&linear_clamp_info(), None)?;
            sets.shadow_compare =
                device.create_sampler(&shadow_compare_info(shadow_filter), None)?;
        }
        for _ in 0..FRAMES_IN_FLIGHT {
            let usage = vk::BufferUsageFlags::UNIFORM_BUFFER;
            sets.frames
                .push(MappedBuffer::new(gpu, usage, FRAME_BYTES)?);
        }
        Ok(sets)
    }

    /// The layout of the sets, set 1 of every pack pipeline's layout.
    pub fn layout(&self) -> vk::DescriptorSetLayout {
        self.layout
    }

    /// The set of the mesh, shadow, sky and additive stages in slot `slot`.
    pub fn scene_set(&self, slot: usize) -> vk::DescriptorSet {
        self.sets[0][slot]
    }

    /// The set of post pass `pass` in slot `slot`.
    pub fn post_set(&self, slot: usize, pass: usize) -> vk::DescriptorSet {
        self.sets[1 + pass][slot]
    }

    /// Writes `bytes` into slot `slot`'s `Frame` buffer.
    ///
    /// # Safety
    /// The last frame submitted in slot `slot` must have finished (its fence was waited on),
    /// and no recorded command buffer still to be submitted may read the buffer.
    // HOT PATH: once per frame while a pack is active; a 304-byte copy.
    pub unsafe fn write_frame(&mut self, slot: usize, bytes: &[u8; FRAME_BYTES]) {
        // SAFETY: forwarded from the caller; the range is the whole buffer.
        unsafe { self.frames[slot].bytes_mut(0, FRAME_BYTES) }.copy_from_slice(bytes);
    }

    /// Points every set at `views` and at its own `Frame` buffer and samplers.
    ///
    /// # Safety
    /// No pending or recorded-but-unsubmitted command buffer may use the sets (the device is
    /// idle, or the sets were never bound). The views must be alive, in the layouts
    /// [`SetViews`] names, for as long as the sets are bound in any submitted frame;
    /// `views.previous` has one view per post pass when `scene_color` is set.
    pub unsafe fn point_at(&self, views: &SetViews<'_>) {
        let image = |view, layout| {
            [vk::DescriptorImageInfo {
                sampler: vk::Sampler::null(),
                image_view: view,
                image_layout: layout,
            }]
        };
        let sampler = |sampler| {
            [vk::DescriptorImageInfo {
                sampler,
                image_view: vk::ImageView::null(),
                image_layout: vk::ImageLayout::UNDEFINED,
            }]
        };
        let read = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let shadow_map = image(views.shadow_map, read);
        let block_textures = image(views.block_textures, read);
        let linear_clamp = sampler(self.linear_clamp);
        let shadow_compare = sampler(self.shadow_compare);
        let block_sampler = sampler(views.block_sampler);
        let scene_color = views.scene_color.map(|view| image(view, read));
        let scene_depth = views
            .scene_depth
            .map(|view| image(view, vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL));
        let previous: Vec<_> = views
            .previous
            .iter()
            .map(|&view| image(view, read))
            .collect();
        let frames: Vec<_> = self
            .frames
            .iter()
            .map(|buffer| {
                [vk::DescriptorBufferInfo {
                    buffer: buffer.handle(),
                    offset: 0,
                    // Lossless: a few hundred bytes.
                    range: FRAME_BYTES as vk::DeviceSize,
                }]
            })
            .collect();

        let mut writes = Vec::new();
        for (group, sets) in self.sets.iter().enumerate() {
            for (set, frame) in sets.iter().zip(&frames) {
                let write = |binding| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(*set)
                        .dst_binding(binding)
                };
                let sampled = vk::DescriptorType::SAMPLED_IMAGE;
                let samplers = vk::DescriptorType::SAMPLER;
                writes.push(
                    write(FRAME_BINDING)
                        .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                        .buffer_info(frame),
                );
                writes.push(
                    write(SHADOW_MAP_BINDING)
                        .descriptor_type(sampled)
                        .image_info(&shadow_map),
                );
                writes.push(
                    write(LINEAR_CLAMP_BINDING)
                        .descriptor_type(samplers)
                        .image_info(&linear_clamp),
                );
                writes.push(
                    write(SHADOW_COMPARE_BINDING)
                        .descriptor_type(samplers)
                        .image_info(&shadow_compare),
                );
                writes.push(
                    write(BLOCK_TEXTURES_BINDING)
                        .descriptor_type(sampled)
                        .image_info(&block_textures),
                );
                writes.push(
                    write(BLOCK_SAMPLER_BINDING)
                        .descriptor_type(samplers)
                        .image_info(&block_sampler),
                );
                // Post sets only (group 0 is the scene stages' set).
                let Some(pass) = group.checked_sub(1) else {
                    continue;
                };
                if let (Some(color), Some(previous)) = (&scene_color, previous.get(pass)) {
                    writes.push(
                        write(SCENE_COLOR_BINDING)
                            .descriptor_type(sampled)
                            .image_info(color),
                    );
                    writes.push(
                        write(PREVIOUS_BINDING)
                            .descriptor_type(sampled)
                            .image_info(previous),
                    );
                }
                if let Some(depth) = &scene_depth {
                    writes.push(
                        write(SCENE_DEPTH_BINDING)
                            .descriptor_type(sampled)
                            .image_info(depth),
                    );
                }
            }
        }
        // SAFETY: the caller guarantees the sets are unused and the views valid in the named
        // layouts. Each binding was declared with the written type by the sets' layout; the
        // buffers have UNIFORM usage and their range is far below `maxUniformBufferRange`
        // (16 KiB on every device), at offset 0. Bindings a set leaves unwritten (the post
        // inputs of the scene set, the depth without a reader) are never statically used:
        // the shader check keeps every stage to its interface's bindings.
        unsafe { self.device.update_descriptor_sets(&writes, &[]) };
    }
}

impl Drop for FrameSets {
    fn drop(&mut self) {
        // SAFETY: the owner drops this after the device went idle and after the pipelines
        // whose layouts name the set layout. Destroying the pool frees the sets. Null handles
        // are ignored. The buffers are fields, dropped after this body.
        unsafe {
            self.device.destroy_sampler(self.linear_clamp, None);
            self.device.destroy_sampler(self.shadow_compare, None);
            self.device.destroy_descriptor_pool(self.pool, None);
            self.device.destroy_descriptor_set_layout(self.layout, None);
        }
    }
}

/// `linear_clamp`: bilinear, no mipmaps, clamped to the edge. Depth images must be read with
/// `texelFetch` through it: linear filtering of depth formats is not guaranteed.
fn linear_clamp_info() -> vk::SamplerCreateInfo<'static> {
    vk::SamplerCreateInfo::default()
        .mag_filter(vk::Filter::LINEAR)
        .min_filter(vk::Filter::LINEAR)
        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .max_lod(0.0)
}

/// `shadow_compare`: passes (1.0, lit) where the reference depth is at most the stored one,
/// filtered by `filter`; outside the map the white border reads as 1.0, so it is lit.
fn shadow_compare_info(filter: vk::Filter) -> vk::SamplerCreateInfo<'static> {
    vk::SamplerCreateInfo::default()
        .mag_filter(filter)
        .min_filter(filter)
        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_BORDER)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_BORDER)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_BORDER)
        .border_color(vk::BorderColor::FLOAT_OPAQUE_WHITE)
        .compare_enable(true)
        .compare_op(vk::CompareOp::LESS_OR_EQUAL)
        .max_lod(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outside_the_shadow_map_is_lit_and_nearer_than_stored_is_lit() {
        let info = shadow_compare_info(vk::Filter::NEAREST);
        assert_eq!(info.compare_enable, vk::TRUE);
        assert_eq!(info.compare_op, vk::CompareOp::LESS_OR_EQUAL);
        assert_eq!(info.border_color, vk::BorderColor::FLOAT_OPAQUE_WHITE);
        assert_eq!(info.address_mode_u, vk::SamplerAddressMode::CLAMP_TO_BORDER);
    }

    #[test]
    fn linear_clamp_filters_and_clamps() {
        let info = linear_clamp_info();
        assert_eq!(info.mag_filter, vk::Filter::LINEAR);
        assert_eq!(info.address_mode_v, vk::SamplerAddressMode::CLAMP_TO_EDGE);
        assert_eq!(info.compare_enable, vk::FALSE);
    }
}
