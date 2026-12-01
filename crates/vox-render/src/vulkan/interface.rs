//! Vulkan state built from a pipeline's interface description (`crate::interface`).
//!
//! The description is the single source of truth: the shader check reads it, and the
//! vertex input state, the push-constant range and the descriptor set layout bindings here
//! are derived from it, so the two cannot drift apart.

use ash::vk;

use crate::interface::{AttributeFormat, PipelineInterface, ResourceBinding, ResourceKind, Stage};

/// The vertex buffer binding: one tightly packed vertex after another. None for a pipeline
/// without attributes, which pulls its data from storage buffers instead.
pub fn vertex_bindings(interface: &PipelineInterface) -> Vec<vk::VertexInputBindingDescription> {
    if interface.attributes.is_empty() {
        return Vec::new();
    }
    vec![vk::VertexInputBindingDescription {
        binding: 0,
        stride: interface.vertex_stride,
        input_rate: vk::VertexInputRate::VERTEX,
    }]
}

/// The vertex attributes, all in binding 0.
pub fn vertex_attributes(
    interface: &PipelineInterface,
) -> Vec<vk::VertexInputAttributeDescription> {
    interface
        .attributes
        .iter()
        .map(|attribute| vk::VertexInputAttributeDescription {
            location: attribute.location,
            binding: 0,
            format: vk_format(attribute.format),
            offset: attribute.offset,
        })
        .collect()
}

/// The pipeline layout's only push-constant range, at offset 0; none for a pipeline without
/// push constants (size 0).
pub fn push_constant_ranges(interface: &PipelineInterface) -> Vec<vk::PushConstantRange> {
    if interface.push_constants.size == 0 {
        return Vec::new();
    }
    vec![vk::PushConstantRange {
        stage_flags: push_constant_stages(interface),
        offset: 0,
        size: interface.push_constants.size,
    }]
}

/// The stage flags a `vkCmdPushConstants` for this pipeline must name: exactly those of
/// the range.
pub fn push_constant_stages(interface: &PipelineInterface) -> vk::ShaderStageFlags {
    stages_flags(interface.push_constants.stages)
}

/// The bindings of a descriptor set layout holding `resources` (all of one set), one
/// descriptor each, visible only to the stages that may use it.
pub fn descriptor_set_bindings(
    resources: &[ResourceBinding],
) -> Vec<vk::DescriptorSetLayoutBinding<'static>> {
    resources
        .iter()
        .map(|resource| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(resource.binding)
                .descriptor_type(descriptor_type(resource.kind))
                .descriptor_count(1)
                .stage_flags(stages_flags(resource.stages))
        })
        .collect()
}

/// The flags of every stage in `stages`.
fn stages_flags(stages: &[Stage]) -> vk::ShaderStageFlags {
    stages
        .iter()
        .fold(vk::ShaderStageFlags::empty(), |flags, &stage| {
            flags | stage_flags(stage)
        })
}

fn stage_flags(stage: Stage) -> vk::ShaderStageFlags {
    match stage {
        Stage::Vertex => vk::ShaderStageFlags::VERTEX,
        Stage::Fragment => vk::ShaderStageFlags::FRAGMENT,
    }
}

/// The descriptor type of a resource kind. Separate image and sampler descriptors, as the
/// shader declares them (see `crate::interface::chunk`).
pub fn descriptor_type(kind: ResourceKind) -> vk::DescriptorType {
    match kind {
        ResourceKind::SampledImage2DArray | ResourceKind::SampledImage2D => {
            vk::DescriptorType::SAMPLED_IMAGE
        }
        ResourceKind::Sampler | ResourceKind::ComparisonSampler => vk::DescriptorType::SAMPLER,
        ResourceKind::StorageBuffer => vk::DescriptorType::STORAGE_BUFFER,
        ResourceKind::UniformFrame => vk::DescriptorType::UNIFORM_BUFFER,
    }
}

/// The Vulkan format of an attribute. Both are required vertex formats in Vulkan 1.0.
fn vk_format(format: AttributeFormat) -> vk::Format {
    match format {
        AttributeFormat::Float32x2 => vk::Format::R32G32_SFLOAT,
        AttributeFormat::Unorm8x4 => vk::Format::R8G8B8A8_UNORM,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interface::{chunk, overlay, pack};

    #[test]
    fn the_chunk_pipeline_has_no_vertex_buffer() {
        assert!(vertex_attributes(&chunk::INTERFACE).is_empty());
        assert!(vertex_bindings(&chunk::INTERFACE).is_empty());
    }

    #[test]
    fn overlay_attributes_follow_the_interface() {
        let attributes = vertex_attributes(&overlay::INTERFACE);
        assert_eq!(attributes[0].format, vk::Format::R32G32_SFLOAT);
        assert_eq!((attributes[0].location, attributes[0].offset), (0, 0));
        assert_eq!(attributes[1].format, vk::Format::R8G8B8A8_UNORM);
        assert_eq!((attributes[1].location, attributes[1].offset), (1, 8));
        assert_eq!(vertex_bindings(&overlay::INTERFACE)[0].stride, 12);
    }

    #[test]
    fn push_constant_ranges_follow_the_interface() {
        let [chunk_range] = push_constant_ranges(&chunk::INTERFACE)[..] else {
            panic!("one range");
        };
        assert_eq!(
            chunk_range.stage_flags,
            vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT
        );
        assert_eq!((chunk_range.offset, chunk_range.size), (0, 96));
        let [overlay_range] = push_constant_ranges(&overlay::INTERFACE)[..] else {
            panic!("one range");
        };
        assert_eq!(overlay_range.stage_flags, vk::ShaderStageFlags::VERTEX);
        assert_eq!((overlay_range.offset, overlay_range.size), (0, 8));
    }

    #[test]
    fn descriptor_bindings_follow_the_interface() {
        let bindings = descriptor_set_bindings(chunk::INTERFACE.resources);
        let seen: Vec<_> = bindings
            .iter()
            .map(|b| (b.binding, b.descriptor_type, b.stage_flags))
            .collect();
        let fragment = vk::ShaderStageFlags::FRAGMENT;
        let vertex = vk::ShaderStageFlags::VERTEX;
        assert_eq!(
            seen,
            [
                (0, vk::DescriptorType::SAMPLED_IMAGE, fragment),
                (1, vk::DescriptorType::SAMPLER, fragment),
                (2, vk::DescriptorType::STORAGE_BUFFER, vertex),
                (3, vk::DescriptorType::STORAGE_BUFFER, vertex),
            ]
        );
        assert!(bindings.iter().all(|b| b.descriptor_count == 1));
        assert!(descriptor_set_bindings(overlay::INTERFACE.resources).is_empty());
    }

    #[test]
    fn pack_screen_stages_have_no_push_range_and_set_1_is_seen_by_both_stages() {
        assert!(push_constant_ranges(&pack::SCREEN).is_empty());
        let bindings = descriptor_set_bindings(&pack::FRAME_SET_RESOURCES);
        let both = vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT;
        assert!(bindings.iter().all(|b| b.stage_flags == both));
        assert_eq!(
            bindings[0].descriptor_type,
            vk::DescriptorType::UNIFORM_BUFFER
        );
        assert_eq!(bindings[6].descriptor_type, vk::DescriptorType::SAMPLER);
    }
}
