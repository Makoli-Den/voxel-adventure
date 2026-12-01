//! What each pipeline provides to its shaders: vertex attributes, push constants and
//! descriptor resources (images, samplers and read-only storage buffers).
//!
//! Every pipeline has one [`PipelineInterface`], defined in its own module. It is the
//! single description of that contract: the Vulkan backend builds the pipeline's vertex
//! input state, push-constant range and descriptor set layout from it, and the shader
//! loader checks every shader of that pipeline against it, so a shader pack cannot ask for
//! an input the pipeline does not feed. The stages a shader pack fills (decision 0021) have
//! theirs in [`pack`].

pub(crate) mod chunk;
pub(crate) mod overlay;
pub(crate) mod pack;

use naga::Scalar;

/// Push-constant bytes every Vulkan 1.0 device guarantees (`maxPushConstantsSize` is at
/// least this). A pipeline that stays within it needs no capability check.
pub(crate) const GUARANTEED_PUSH_CONSTANT_SIZE: u32 = 128;

/// Bytes of one 32-bit float, in vertex data and in push constants.
const F32_SIZE: u32 = size_of::<f32>() as u32;

/// How an attribute is stored in the vertex buffer, and therefore what the shader sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttributeFormat {
    /// Two `f32` values; the shader sees a `vec2`.
    Float32x2,
    /// Four `u8` values normalized to `0.0..=1.0` (`value / 255`); the shader sees a `vec4`.
    Unorm8x4,
}

impl AttributeFormat {
    /// Number of components the shader input has.
    pub(crate) const fn components(self) -> u32 {
        match self {
            Self::Unorm8x4 => 4,
            Self::Float32x2 => 2,
        }
    }

    /// The scalar type of each component as the shader sees it: float and normalized formats
    /// arrive as 32-bit floats.
    pub(crate) const fn shader_scalar(self) -> Scalar {
        match self {
            Self::Float32x2 | Self::Unorm8x4 => Scalar::F32,
        }
    }

    /// The GLSL type a shader must declare for this attribute.
    pub(crate) const fn glsl_type(self) -> &'static str {
        match self {
            Self::Float32x2 => "vec2",
            Self::Unorm8x4 => "vec4",
        }
    }

    /// Bytes the attribute occupies in a vertex: its components times the bytes each
    /// one is stored in.
    pub(crate) const fn size(self) -> u32 {
        self.components() * self.component_size()
    }

    /// Bytes one component is stored in, in the vertex buffer.
    const fn component_size(self) -> u32 {
        match self {
            Self::Unorm8x4 => size_of::<u8>() as u32,
            Self::Float32x2 => F32_SIZE,
        }
    }
}

/// A shader stage the pipelines use. Only these two exist in a graphics pipeline built
/// by the renderer, so every match over it is exhaustive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// The vertex shader.
    Vertex,
    /// The fragment shader.
    Fragment,
}

impl Stage {
    /// The stage's name as error messages use it.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Vertex => "vertex",
            Self::Fragment => "fragment",
        }
    }
}

/// One vertex attribute a pipeline feeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VertexAttribute {
    /// `layout(location = ...)` in the vertex shader.
    pub(crate) location: u32,
    /// Byte offset inside a vertex.
    pub(crate) offset: u32,
    /// Storage format in the vertex buffer.
    pub(crate) format: AttributeFormat,
}

/// The one push-constant range of a pipeline, at offset 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PushConstants {
    /// The shader stages that may read them, each listed once. The range is declared for
    /// all of them together, so every push names all of them.
    pub(crate) stages: &'static [Stage],
    /// Size of the range in bytes; 0 for a pipeline without push constants (no range).
    pub(crate) size: u32,
}

impl PushConstants {
    /// Whether a shader of `stage` may read the push constants.
    pub(crate) fn visible_to(&self, stage: Stage) -> bool {
        self.stages.contains(&stage)
    }

    /// The stages that may read them, for error messages: "vertex" or "vertex and fragment".
    pub(crate) fn stage_names(&self) -> String {
        stage_names(self.stages)
    }
}

/// `stages` for error messages: "vertex" or "vertex and fragment".
pub(crate) fn stage_names(stages: &[Stage]) -> String {
    let names: Vec<&str> = stages.iter().map(|stage| stage.name()).collect();
    names.join(" and ")
}

/// The kind of a descriptor resource, and therefore what the shader must declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResourceKind {
    /// A sampled 2D array image of floats (a `UNORM` format), without a sampler; the shader
    /// declares a `texture2DArray`.
    SampledImage2DArray,
    /// A sampler on its own, without comparison; the shader declares a `sampler`.
    Sampler,
    /// A storage buffer the shader only reads; it declares a `readonly buffer` block. Writes
    /// from the vertex stage would need an optional device feature
    /// (`vertexPipelineStoresAndAtomics`), so the check rejects them.
    StorageBuffer,
    /// The engine's per-frame uniform block (`pack::FRAME_MEMBERS`); the shader declares a
    /// std140 `uniform` block whose members are a prefix of it.
    UniformFrame,
    /// A sampled 2D image of floats (a colour or a depth image); the shader declares a
    /// `texture2D`. naga turns it into a depth image once it is sampled with a comparison
    /// sampler, which Vulkan treats the same.
    SampledImage2D,
    /// A sampler that compares against a depth reference; the shader declares a
    /// `samplerShadow`.
    ComparisonSampler,
}

impl ResourceKind {
    /// The GLSL type a shader must declare for this resource.
    pub(crate) const fn glsl_type(self) -> &'static str {
        match self {
            Self::SampledImage2DArray => "texture2DArray",
            Self::Sampler => "sampler",
            Self::StorageBuffer => "readonly buffer",
            Self::UniformFrame => "uniform Frame",
            Self::SampledImage2D => "texture2D",
            Self::ComparisonSampler => "samplerShadow",
        }
    }
}

/// One descriptor resource a pipeline provides: `layout(set = ..., binding = ...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResourceBinding {
    /// The descriptor set.
    pub(crate) set: u32,
    /// The binding inside the set.
    pub(crate) binding: u32,
    /// What is bound there.
    pub(crate) kind: ResourceKind,
    /// The shader stages that may use it, each listed once.
    pub(crate) stages: &'static [Stage],
}

/// Everything a pipeline provides to its shaders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PipelineInterface {
    /// Bytes from one vertex to the next, in a single buffer binding; 0 for a pipeline without
    /// vertex attributes, which then has no vertex buffer at all.
    pub(crate) vertex_stride: u32,
    /// Every vertex attribute, each at a distinct location; may be empty.
    pub(crate) attributes: &'static [VertexAttribute],
    /// The push-constant range.
    pub(crate) push_constants: PushConstants,
    /// Every descriptor resource, each at a distinct set and binding; empty if the pipeline
    /// has no descriptor set. A shader may use any subset of them and nothing else.
    pub(crate) resources: &'static [ResourceBinding],
}

/// The descriptor set of the chunk meshes: the only set the built-in pipelines have. The
/// shader-pack stages add [`pack::FRAME_SET`]; every Vulkan 1.0 device binds at least four sets
/// (`maxBoundDescriptorSets`).
pub(crate) const RESOURCE_SET: u32 = 0;

impl PipelineInterface {
    /// The attribute at `location`, if the pipeline feeds one there.
    pub(crate) fn attribute(&self, location: u32) -> Option<VertexAttribute> {
        self.attributes
            .iter()
            .copied()
            .find(|attribute| attribute.location == location)
    }

    /// The resource at `binding` of descriptor set `set`, if the pipeline provides one there.
    pub(crate) fn resource(&self, set: u32, binding: u32) -> Option<ResourceBinding> {
        self.resources
            .iter()
            .copied()
            .find(|resource| resource.set == set && resource.binding == binding)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [&PipelineInterface; 2] = [&chunk::INTERFACE, &overlay::INTERFACE];

    fn end(attribute: &VertexAttribute) -> u32 {
        attribute.offset + attribute.format.size()
    }

    #[test]
    fn attributes_cover_the_whole_stride() {
        for interface in ALL {
            let last = interface.attributes.iter().map(end).max().unwrap_or(0);
            assert_eq!(last, interface.vertex_stride, "{interface:?}");
        }
    }

    #[test]
    fn attributes_do_not_overlap() {
        for interface in ALL {
            for (i, a) in interface.attributes.iter().enumerate() {
                for b in &interface.attributes[i + 1..] {
                    assert!(end(a) <= b.offset || end(b) <= a.offset, "{a:?} {b:?}");
                }
            }
        }
    }

    #[test]
    fn locations_are_distinct() {
        for interface in ALL {
            for (i, a) in interface.attributes.iter().enumerate() {
                for b in &interface.attributes[i + 1..] {
                    assert_ne!(a.location, b.location);
                }
            }
        }
    }

    #[test]
    fn push_constants_fit_every_device() {
        for interface in ALL {
            assert!(interface.push_constants.size <= GUARANTEED_PUSH_CONSTANT_SIZE);
            // Vulkan requires the size of a push-constant range to be a multiple of 4.
            assert_eq!(interface.push_constants.size % 4, 0);
        }
    }

    #[test]
    fn resources_live_in_the_one_set_at_distinct_bindings() {
        for interface in ALL {
            for (i, a) in interface.resources.iter().enumerate() {
                assert_eq!(a.set, RESOURCE_SET, "{a:?}");
                for b in &interface.resources[i + 1..] {
                    assert_ne!(a.binding, b.binding);
                }
            }
        }
    }

    #[test]
    fn only_the_chunk_pipeline_has_resources() {
        assert!(overlay::INTERFACE.resources.is_empty());
        let chunk = chunk::INTERFACE;
        assert_eq!(chunk.resource(RESOURCE_SET, 0), Some(chunk.resources[0]));
        assert_eq!(chunk.resource(RESOURCE_SET, 2), Some(chunk.resources[2]));
        assert_eq!(chunk.resource(RESOURCE_SET, 4), None);
        assert_eq!(chunk.resource(1, 0), None);
    }

    #[test]
    fn formats_match_their_glsl_types() {
        assert_eq!(AttributeFormat::Float32x2.size(), 8);
        assert_eq!(AttributeFormat::Unorm8x4.size(), 4);
        assert_eq!(AttributeFormat::Unorm8x4.shader_scalar(), Scalar::F32);
        assert_eq!(AttributeFormat::Unorm8x4.glsl_type(), "vec4");
    }

    #[test]
    fn lookup_by_location() {
        let overlay = overlay::INTERFACE;
        assert_eq!(overlay.attribute(1), Some(overlay.attributes[1]));
        assert_eq!(overlay.attribute(2), None);
        assert_eq!(chunk::INTERFACE.attribute(0), None);
    }
}
