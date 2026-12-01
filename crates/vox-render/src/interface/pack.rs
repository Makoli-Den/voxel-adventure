//! What the renderer provides to the stages a shader pack fills (decision 0021): the engine
//! inputs in descriptor set 1, the `Frame` uniform block, and one interface per kind of stage.
//!
//! # Set 1
//! One set layout for every pack stage. A stage may declare only the bindings its interface
//! below lists (the shader check enforces it):
//!
//! | binding | GLSL | content | stages |
//! |---|---|---|---|
//! | 0 | `uniform Frame` (std140) | the per-frame values below | all |
//! | 1 | `texture2D` | `scene_color`: opaque, water, sky and additive result | post |
//! | 2 | `texture2D` | `previous`: the last post output (`scene_color` for the first pass) | post |
//! | 3 | `texture2D` | `scene_depth`: the depth buffer, only for an effect that needs `scene_depth` | post |
//! | 4 | `texture2D` | `shadow_map`: `D16_UNORM`, 0 at the sun, 1 far; a 1x1 map at 1 ("all lit") without a shadow stage | chunk, water, sky, additive, post |
//! | 5 | `sampler` | `linear_clamp`: linear, clamp to edge | where 1-4 are |
//! | 6 | `samplerShadow` | `shadow_compare`: passes (1.0, lit) where the reference depth is at most the stored one; white border | where 1-4 are |
//! | 7 | `texture2DArray` | the block textures | sky, additive, post |
//! | 8 | `sampler` | the block sampler | sky, additive, post |
//!
//! Depth formats rarely filter linearly: read `scene_depth` with `texelFetch`. naga turns
//! `shadow_map` into a depth image once it is sampled through `sampler2DShadow(shadow_map,
//! shadow_compare)`; the same shader can then not also read it through `sampler2D`.
//!
//! # Frame (binding 0)
//! std140, every member a `mat4` or a `vec4`, so the offsets are plain sums. A shader may
//! declare a prefix of it (names are free, offsets and types are checked):
//!
//! | byte | GLSL | content |
//! |---|---|---|
//! | 0 | `mat4 view_projection` | the camera's, without translation (camera-relative, decision 0015) |
//! | 64 | `mat4 inverse_view_projection` | its inverse: clip space to a camera-relative position |
//! | 128 | `mat4 light_view_projection` | camera-relative position to the shadow map's clip space |
//! | 192 | `vec4 camera` | `xyz` camera position in blocks, wrapped to `0..CAMERA_WRAP` for noise; `w` 0 |
//! | 208 | `vec4 sun` | `xyz` unit direction towards the sun, `w` time of day 0..1 (0 midnight) |
//! | 224 | `vec4 resolution` | `w, h, 1/w, 1/h` of the drawn image in pixels |
//! | 240 | `vec4 fog` | the chunk push block's fog `vec4` |
//! | 256 | `vec4 fog_color` | the fog colour, `a` 1 |
//! | 272 | `vec4 time` | `x` seconds since start wrapped at `TIME_WRAP`, `y` last frame time in seconds |
//! | 288 | `vec4 depth` | `x` the near plane in blocks, `y` 1 for reversed Z, 0 for standard |
//!
//! # Stages
//! - **shadow:** chunk meshes from the sun, depth only. Set 0 as the chunk pipeline, the chunk
//!   push block, and `Frame`. The vertex shader places corners with `light_view_projection`.
//! - **chunk, water:** set 0 and the push block as today, plus `Frame` and the shadow map with
//!   both samplers.
//! - **sky, additive:** `Frame`, the shadow map, both samplers and the block textures. The sky
//!   is a fragment shader behind the engine's [`FULLSCREEN_VERTEX`] (`location 0 in vec2
//!   v_uv`, 0..1 from the top-left); the additive stage draws `6 x instances` vertices with
//!   no buffers.
//! - **post:** as sky, plus `scene_color` and `previous` (and `scene_depth` with the need),
//!   behind the engine's [`FULLSCREEN_VERTEX`].
//!
//! No stage has push constants except shadow, chunk and water.

use super::chunk::{self, MAT4_SIZE, PUSH_CONSTANT_SIZE, RESOURCES as CHUNK_RESOURCES, VEC4_SIZE};
use super::{PipelineInterface, PushConstants, ResourceBinding, ResourceKind, Stage};

/// The descriptor set of the engine inputs, right after the chunk set (`RESOURCE_SET`).
pub(crate) const FRAME_SET: u32 = 1;

// Mesh draws bind the chunk set and set 1 in one call, as neighbours.
const _: () = assert!(FRAME_SET == super::RESOURCE_SET + 1);

/// Binding of the `Frame` uniform block.
pub(crate) const FRAME_BINDING: u32 = 0;
/// Binding of `scene_color`.
pub(crate) const SCENE_COLOR_BINDING: u32 = 1;
/// Binding of `previous`.
pub(crate) const PREVIOUS_BINDING: u32 = 2;
/// Binding of `scene_depth`.
pub(crate) const SCENE_DEPTH_BINDING: u32 = 3;
/// Binding of `shadow_map`.
pub(crate) const SHADOW_MAP_BINDING: u32 = 4;
/// Binding of the `linear_clamp` sampler.
pub(crate) const LINEAR_CLAMP_BINDING: u32 = 5;
/// Binding of the `shadow_compare` sampler.
pub(crate) const SHADOW_COMPARE_BINDING: u32 = 6;
/// Binding of the block textures in set 1.
pub(crate) const BLOCK_TEXTURES_BINDING: u32 = 7;
/// Binding of the block sampler in set 1.
pub(crate) const BLOCK_SAMPLER_BINDING: u32 = 8;

/// Most post passes of all effects together (decision 0021, point 2).
pub(crate) const MAX_POST_PASSES: usize = 8;

/// Most instances of the additive stage (decision 0021, point 2).
pub(crate) const MAX_ADDITIVE_INSTANCES: u32 = 4_096;

/// Vertices of one additive instance: a quad as two triangles, no index buffer.
pub(crate) const ADDITIVE_VERTICES_PER_INSTANCE: u32 = 6;

/// Vertices of the engine's fullscreen pass: one triangle covering the screen.
pub(crate) const FULLSCREEN_VERTICES: u32 = 3;

/// Where `Frame::camera` wraps, in blocks: large enough for noise periods, small enough that
/// `f32` keeps sub-block steps.
pub(crate) const CAMERA_WRAP: f64 = 4_096.0;

/// Where `Frame::time.x` wraps, in seconds: an hour keeps `f32` steps far below a frame.
pub(crate) const TIME_WRAP: f64 = 3_600.0;

/// The type of one `Frame` member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameMember {
    /// A `mat4` of `f32`, column-major.
    Mat4,
    /// A `vec4` of `f32`.
    Vec4,
}

impl FrameMember {
    /// Bytes of the member; under std140 the next member starts right after it.
    pub(crate) const fn size(self) -> u32 {
        match self {
            Self::Mat4 => MAT4_SIZE,
            Self::Vec4 => VEC4_SIZE,
        }
    }
}

/// The members of `Frame` in order, as the module docs list them.
pub(crate) const FRAME_MEMBERS: [FrameMember; 10] = [
    FrameMember::Mat4, // view_projection
    FrameMember::Mat4, // inverse_view_projection
    FrameMember::Mat4, // light_view_projection
    FrameMember::Vec4, // camera
    FrameMember::Vec4, // sun
    FrameMember::Vec4, // resolution
    FrameMember::Vec4, // fog
    FrameMember::Vec4, // fog_color
    FrameMember::Vec4, // time
    FrameMember::Vec4, // depth
];

/// Byte offset of `view_projection`.
pub(crate) const VIEW_PROJECTION_OFFSET: u32 = 0;
/// Byte offset of `inverse_view_projection`.
pub(crate) const INVERSE_VIEW_PROJECTION_OFFSET: u32 = VIEW_PROJECTION_OFFSET + MAT4_SIZE;
/// Byte offset of `light_view_projection`.
pub(crate) const LIGHT_VIEW_PROJECTION_OFFSET: u32 = INVERSE_VIEW_PROJECTION_OFFSET + MAT4_SIZE;
/// Byte offset of `camera`.
pub(crate) const CAMERA_OFFSET: u32 = LIGHT_VIEW_PROJECTION_OFFSET + MAT4_SIZE;
/// Byte offset of `sun`.
pub(crate) const SUN_OFFSET: u32 = CAMERA_OFFSET + VEC4_SIZE;
/// Byte offset of `resolution`.
pub(crate) const RESOLUTION_OFFSET: u32 = SUN_OFFSET + VEC4_SIZE;
/// Byte offset of `fog`.
pub(crate) const FOG_OFFSET: u32 = RESOLUTION_OFFSET + VEC4_SIZE;
/// Byte offset of `fog_color`.
pub(crate) const FOG_COLOR_OFFSET: u32 = FOG_OFFSET + VEC4_SIZE;
/// Byte offset of `time`.
pub(crate) const TIME_OFFSET: u32 = FOG_COLOR_OFFSET + VEC4_SIZE;
/// Byte offset of `depth`.
pub(crate) const DEPTH_OFFSET: u32 = TIME_OFFSET + VEC4_SIZE;
/// Bytes of the whole block, far below the 16 KiB uniform range every device has.
pub(crate) const FRAME_SIZE: u32 = DEPTH_OFFSET + VEC4_SIZE;

/// The byte offset of each `Frame` member, in order.
pub(crate) fn frame_member_offsets() -> impl Iterator<Item = (u32, FrameMember)> {
    FRAME_MEMBERS.iter().scan(0, |offset, &member| {
        let at = *offset;
        *offset += member.size();
        Some((at, member))
    })
}

/// Both stages of a pack pipeline.
const BOTH: &[Stage] = &[Stage::Vertex, Stage::Fragment];

/// A set-1 resource visible to both stages.
const fn input(binding: u32, kind: ResourceKind) -> ResourceBinding {
    ResourceBinding {
        set: FRAME_SET,
        binding,
        kind,
        stages: BOTH,
    }
}

const FRAME: ResourceBinding = input(FRAME_BINDING, ResourceKind::UniformFrame);
const SCENE_COLOR: ResourceBinding = input(SCENE_COLOR_BINDING, ResourceKind::SampledImage2D);
const PREVIOUS: ResourceBinding = input(PREVIOUS_BINDING, ResourceKind::SampledImage2D);
const SCENE_DEPTH: ResourceBinding = input(SCENE_DEPTH_BINDING, ResourceKind::SampledImage2D);
const SHADOW_MAP: ResourceBinding = input(SHADOW_MAP_BINDING, ResourceKind::SampledImage2D);
const LINEAR_CLAMP: ResourceBinding = input(LINEAR_CLAMP_BINDING, ResourceKind::Sampler);
const SHADOW_COMPARE: ResourceBinding =
    input(SHADOW_COMPARE_BINDING, ResourceKind::ComparisonSampler);
const BLOCK_TEXTURES: ResourceBinding =
    input(BLOCK_TEXTURES_BINDING, ResourceKind::SampledImage2DArray);
const BLOCK_SAMPLER: ResourceBinding = input(BLOCK_SAMPLER_BINDING, ResourceKind::Sampler);

/// Every binding of set 1: the Vulkan set layout is built from this list.
pub(crate) const FRAME_SET_RESOURCES: [ResourceBinding; 9] = [
    FRAME,
    SCENE_COLOR,
    PREVIOUS,
    SCENE_DEPTH,
    SHADOW_MAP,
    LINEAR_CLAMP,
    SHADOW_COMPARE,
    BLOCK_TEXTURES,
    BLOCK_SAMPLER,
];

// The chunk set's resources, listed at the index of their binding.
const CHUNK_IMAGE: ResourceBinding = CHUNK_RESOURCES[chunk::BLOCK_TEXTURES_BINDING as usize];
const CHUNK_SAMPLER: ResourceBinding = CHUNK_RESOURCES[chunk::BLOCK_SAMPLER_BINDING as usize];
const CHUNK_QUADS: ResourceBinding = CHUNK_RESOURCES[chunk::QUADS_BINDING as usize];
const CHUNK_DRAWS: ResourceBinding = CHUNK_RESOURCES[chunk::DRAWS_BINDING as usize];

/// The chunk push block, shared by the stages that draw chunk meshes.
const CHUNK_PUSH: PushConstants = PushConstants {
    stages: BOTH,
    size: PUSH_CONSTANT_SIZE,
};

/// No push constants.
const NO_PUSH: PushConstants = PushConstants {
    stages: &[],
    size: 0,
};

/// A pack interface without vertex inputs, as every pack stage is.
const fn stage(
    push_constants: PushConstants,
    resources: &'static [ResourceBinding],
) -> PipelineInterface {
    PipelineInterface {
        vertex_stride: 0,
        attributes: &[],
        push_constants,
        resources,
    }
}

/// The shadow stage.
pub(crate) const SHADOW: PipelineInterface = stage(
    CHUNK_PUSH,
    &[CHUNK_IMAGE, CHUNK_SAMPLER, CHUNK_QUADS, CHUNK_DRAWS, FRAME],
);

/// The chunk and water stages of a pack.
pub(crate) const MESH: PipelineInterface = stage(
    CHUNK_PUSH,
    &[
        CHUNK_IMAGE,
        CHUNK_SAMPLER,
        CHUNK_QUADS,
        CHUNK_DRAWS,
        FRAME,
        SHADOW_MAP,
        LINEAR_CLAMP,
        SHADOW_COMPARE,
    ],
);

/// The sky and additive stages.
pub(crate) const SCREEN: PipelineInterface = stage(
    NO_PUSH,
    &[
        FRAME,
        SHADOW_MAP,
        LINEAR_CLAMP,
        SHADOW_COMPARE,
        BLOCK_TEXTURES,
        BLOCK_SAMPLER,
    ],
);

/// A post pass of an effect without the `scene_depth` need.
pub(crate) const POST: PipelineInterface = stage(
    NO_PUSH,
    &[
        FRAME,
        SCENE_COLOR,
        PREVIOUS,
        SHADOW_MAP,
        LINEAR_CLAMP,
        SHADOW_COMPARE,
        BLOCK_TEXTURES,
        BLOCK_SAMPLER,
    ],
);

/// A post pass of an effect with the `scene_depth` need.
pub(crate) const POST_WITH_DEPTH: PipelineInterface = stage(
    NO_PUSH,
    &[
        FRAME,
        SCENE_COLOR,
        PREVIOUS,
        SCENE_DEPTH,
        SHADOW_MAP,
        LINEAR_CLAMP,
        SHADOW_COMPARE,
        BLOCK_TEXTURES,
        BLOCK_SAMPLER,
    ],
);

/// Names the engine's fullscreen vertex shader in error messages.
pub(crate) const FULLSCREEN_VERTEX_NAME: &str = "engine:shaders/fullscreen.vert";

/// The engine's vertex shader of the sky and post stages: one triangle covering the screen at
/// the far depth (`Frame::depth.y` picks it), `v_uv` 0..1 from the top-left corner. Part of
/// the engine, not of a pack, so packs cannot break the fullscreen passes.
pub(crate) const FULLSCREEN_VERTEX: &str = r#"#version 450
layout(set = 1, binding = 0, std140) uniform Frame {
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
    vec4 camera;
    vec4 sun;
    vec4 resolution;
    vec4 fog;
    vec4 fog_color;
    vec4 time;
    vec4 depth;
} frame;

layout(location = 0) out vec2 v_uv;

void main() {
    // Vertices 0, 1, 2 give the corners (0, 0), (2, 0), (0, 2): the triangle covers 0..1.
    vec2 corner = vec2(float((gl_VertexIndex << 1) & 2), float(gl_VertexIndex & 2));
    v_uv = corner;
    // The far depth: 0 with reversed Z (depth.y is 1), 1 with standard depth.
    gl_Position = vec4(corner * 2.0 - 1.0, 1.0 - frame.depth.y, 1.0);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_is_three_matrices_then_seven_vectors() {
        assert_eq!(LIGHT_VIEW_PROJECTION_OFFSET, 128);
        assert_eq!(CAMERA_OFFSET, 192);
        assert_eq!(SUN_OFFSET, 208);
        assert_eq!(DEPTH_OFFSET, 288);
        assert_eq!(FRAME_SIZE, 304);
        let offsets: Vec<u32> = frame_member_offsets().map(|(offset, _)| offset).collect();
        assert_eq!(
            offsets,
            [
                VIEW_PROJECTION_OFFSET,
                INVERSE_VIEW_PROJECTION_OFFSET,
                LIGHT_VIEW_PROJECTION_OFFSET,
                CAMERA_OFFSET,
                SUN_OFFSET,
                RESOLUTION_OFFSET,
                FOG_OFFSET,
                FOG_COLOR_OFFSET,
                TIME_OFFSET,
                DEPTH_OFFSET,
            ]
        );
    }

    #[test]
    fn every_stage_binding_is_one_of_set_1_or_the_chunk_set() {
        for interface in [SHADOW, MESH, SCREEN, POST, POST_WITH_DEPTH] {
            for resource in interface.resources {
                let known =
                    FRAME_SET_RESOURCES.contains(resource) || CHUNK_RESOURCES.contains(resource);
                assert!(known, "{resource:?}");
            }
        }
        for (i, a) in FRAME_SET_RESOURCES.iter().enumerate() {
            assert_eq!(a.set, FRAME_SET);
            assert_eq!(a.binding as usize, i);
        }
    }

    #[test]
    fn only_post_reads_the_scene_and_only_with_the_need_its_depth() {
        let has = |interface: &PipelineInterface, binding| {
            interface.resource(FRAME_SET, binding).is_some()
        };
        for interface in [SHADOW, MESH, SCREEN] {
            assert!(!has(&interface, SCENE_COLOR_BINDING) && !has(&interface, PREVIOUS_BINDING));
            assert!(!has(&interface, SCENE_DEPTH_BINDING));
        }
        assert!(has(&POST, PREVIOUS_BINDING) && !has(&POST, SCENE_DEPTH_BINDING));
        assert!(has(&POST_WITH_DEPTH, SCENE_DEPTH_BINDING));
        assert!(
            !has(&SHADOW, SHADOW_MAP_BINDING),
            "the shadow pass writes it"
        );
    }
}
