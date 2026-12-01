//! What the chunk pipeline provides to its shaders: the packed quads and per-draw entries in
//! storage buffers, push constants and the block textures (decision 0018).
//!
//! # No vertex inputs
//! The pipeline has no vertex attributes and no vertex buffer. The vertex shader pulls its data
//! (vertex pulling): `gl_VertexIndex >> 2` is the quad in the mesh pool and `gl_VertexIndex & 3`
//! the corner, `gl_InstanceIndex` the draw. A shared index buffer repeats the pattern
//! `4q + {0, 1, 2, 0, 2, 3}`, two counter-clockwise triangles per quad, and every draw starts at
//! index 0 with `vertexOffset` = 4 x its first quad in the pool, `instanceCount` 1 and
//! `firstInstance` its draw number.
//!
//! # Packed quads (binding 2)
//! `readonly buffer Quads { uvec2 quads[]; }`: every quad of every mesh, two little-endian `u32`
//! words each, laid out by `vox_world::ChunkQuad`:
//!
//! | word | bits   | content |
//! |------|--------|---------|
//! | 0    | 0..15  | cell x, y, z of the quad's lowest cell, 5 bits each (0..=31) |
//! | 0    | 15..20 | width - 1, along the face's U axis |
//! | 0    | 20..25 | height - 1, along the face's V axis |
//! | 0    | 25..28 | face index, `vox_world::Face::ALL` order |
//! | 1    | 0..16  | texture layer of the block texture array |
//! | 1    | 16..22 | water quads: the water cells below the quad's top, 63 = deep; 0 otherwise |
//!
//! The corner `c` of a quad lies at `cell + FACE_CORNERS[face][c] * size` cells, with `size` 1
//! along the normal, the width along U and the height along V. The four corners of a face are
//! `vox_world::Face::corners`, counter-clockwise seen from outside. Positions count **cells** of
//! the mesh's tile, `0..=32` per axis: a cell is one block in a chunk (level 0) and
//! `vox_world::cell_extent(level)` blocks per axis in a level-of-detail tile (decisions 0015,
//! 0019). Unused bits are zero.
//!
//! # Per-draw entries (binding 3)
//! `struct Draw { vec4 origin; vec4 cell; };` and `readonly buffer Draws { Draw draws[]; }`,
//! indexed by `gl_InstanceIndex`, 32 bytes per entry (std430):
//! - `origin.xyz`: the lowest corner of the draw's chunk or tile, `TilePos::origin()`, minus the
//!   camera position, in blocks; `w` 0.
//! - `cell.xyz`: the size of one cell in blocks per axis, `vox_world::cell_extent(level)` (1.0
//!   for a chunk, exact in `f32`); `w` 0. The axes may differ, so a shader must not assume a
//!   cube.
//!
//! Written by the CPU every frame (decision 0015, camera-relative drawing), one buffer per frame
//! in flight.
//!
//! # Shader contract
//! Positions reach the shaders **relative to the camera**: the renderer subtracts the camera
//! position from each tile origin on the CPU in `f64` and pushes a matrix without the camera's
//! translation, so the numbers the GPU sees stay small and `f32` keeps sub-block precision
//! however far the camera is from the world origin.
//!
//! The renderer skips meshes whose box lies outside the view. The box spans the whole tile on
//! X and Z (32 cells) and on Y the mesh's lowest to highest corner (`crate::tile_box`), so a
//! vertex shader must place every vertex where the renderer expects it:
//! `origin.xyz + corner * cell.xyz` with no displacement. A shader pack that moves vertices
//! (waves, wind) must keep them within that box, or meshes will disappear at the screen edges.
//!
//! The renderer also skips, per mesh, the face directions the camera cannot be in front of
//! (per-direction culling, `crate::face_culling`): it assumes every triangle faces the
//! direction of its group, as the quad's face index says. A vertex shader must not turn or
//! tilt faces (no rotation, no per-vertex displacement that changes a face's orientation), or
//! faces that should show from the camera's side are not drawn.
//!
//! # Water (decision 0020)
//! The water pipeline uses this same interface: `chunk.vert` with `water.frag` instead of
//! `chunk.frag`, the same descriptor set and push block. It draws each mesh's water quads (the
//! last part of its range) after every opaque quad of the frame, depth tested without depth
//! write, without face culling, blended "over" by the fragment alpha (opaque where the window's
//! format cannot blend). The vertex shader writes the water depth for it:
//!
//! ```glsl
//! layout(location = 4) flat out float v_water_depth;
//! v_water_depth = float((quad.y >> 16) & 63u) * draw.cell.y;   // cells to blocks
//! ```
//!
//! A `chunk.vert` from a pack must write it too, otherwise the water pipeline fails the link
//! check at startup. The built-in `water.frag` turns the depth into alpha: the light path
//! `depth / max(|v_offset.y| / length(v_offset), MIN_SINE)` hides
//! `max(SURFACE_ALPHA, 1 - exp2(-path / WATER_HALF_PATH))`, the underside
//! (`!gl_FrontFacing`) has `UNDERSIDE_ALPHA`, and the colour is fogged like `chunk.frag`.
//!
//! # Push constants
//! One range for the vertex and the fragment stage, 96 bytes at offset 0, the same values for
//! every draw of a frame (pushed after binding the chunk and the water pipeline). Floats are little-endian `f32`. Every push names both stages, so either shader may
//! declare the whole block (or a prefix of it):
//!
//! | byte   | content                                                         | GLSL   |
//! |--------|-----------------------------------------------------------------|--------|
//! | 0..64  | the camera's view-projection without its translation, column-major | `mat4` |
//! | 64..80 | fog: `x` edge start, `y` edge end (blocks from the camera), `z` `1 / (end - start)`, `w` `1 / haze_half_distance^2` | `vec4` |
//! | 80..96 | fog colour, `rgb` the sky colour the frame is cleared to, `a` 1  | `vec4` |
//!
//! - **Fog:** the fraction of a fragment's colour replaced by the fog colour is
//!   `1 - (1 - haze) * (1 - edge)`, with `distance` the straight-line (radial) distance from
//!   the camera, so the fog does not change when the camera turns (`crate::Fog`).
//!   - `edge = smoothstep(start, end, distance)`. `z` saves the division and is 0 while the
//!     edge fade is off (`start` and `end` are 0 then): a shader that computes
//!     `clamp((distance - x) * z, 0, 1)` needs no special case. Do not call GLSL
//!     `smoothstep(x, y, ...)` directly, it is undefined while the edge fade is off.
//!   - `haze = 1 - exp2(-distance * distance * w)`: half at `haze_half_distance`, 0 when `w`
//!     is 0 (no haze).
//! - **Fog colour:** equal to the clear colour, so a fully fogged face cannot be told from
//!   the sky and the end of the loaded terrain is invisible.
//!
//! A `mat4` followed by `vec4`s has these offsets under the std430 rules push constants
//! use, so a shader can declare the block as written in the table.
//!
//! # Texture coordinates
//! The built-in `chunk.vert` derives them from the position **in blocks**, so a texture
//! repeats once per block at every level of detail:
//!
//! ```glsl
//! vec3 local = position * draw.cell.xyz;   // cells to blocks, per axis
//! v_uv = vec2(dot(local, FACE_U[face]), dot(local, FACE_V[face]));
//! ```
//!
//! `FACE_U` and `FACE_V` are unit axes per face. A greedy quad `w` cells wide along an axis
//! whose cells are `c` blocks spans `w * c` blocks and the same number of texture repeats; its
//! corners land on whole numbers, as do tile origins, so the pattern lines up with full-detail
//! chunks and tiles of other levels (repeat addressing). The mip level comes from the screen
//! derivatives of `v_uv`, so a far tile samples the same small levels a far chunk would. The
//! lines are pinned by tests in `shader/mod.rs`, which also check a quad with cells of
//! 4 x 2 x 4 blocks and unpack every quad of real chunk meshes with the shader's tables.
//!
//! # Descriptor resources
//! One descriptor set (set 0) per frame in flight; bindings 0 and 1 are the same in each:
//!
//! | binding | stage    | content                 | GLSL                                       |
//! |---------|----------|-------------------------|--------------------------------------------|
//! | 0       | fragment | the block texture array | `uniform texture2DArray block_textures;`   |
//! | 1       | fragment | its sampler             | `uniform sampler block_sampler;`           |
//! | 2       | vertex   | the packed quads        | `readonly buffer Quads { uvec2 quads[]; };` |
//! | 3       | vertex   | the per-draw entries    | `readonly buffer Draws { Draw draws[]; };` |
//!
//! The block textures (decision 0013) are a 2D array image, one layer per texture, with a full
//! mip chain down to 1x1, and a separate sampler that repeats, filters with `NEAREST` within a
//! level and blends `LINEAR` between levels. Sample with
//! `texture(sampler2DArray(block_textures, block_sampler), vec3(uv, layer))`. The image and
//! sampler are separate because naga's GLSL front end rejects a combined `sampler2DArray`
//! uniform. A shader may declare any subset of the four resources; a buffer must be `readonly`
//! (the check rejects writes) and its block exactly one runtime-sized array (`T name[];`), whose
//! indices are clamped to the bound range; the element type is not checked.

use super::{
    F32_SIZE, GUARANTEED_PUSH_CONSTANT_SIZE, PipelineInterface, PushConstants, RESOURCE_SET,
    ResourceBinding, ResourceKind, Stage,
};

/// Floats in a GLSL `vec4`: the four homogeneous coordinates `x, y, z, w`.
pub(crate) const VEC4_FLOATS: u32 = 4;

/// Bytes of a `vec4` of `f32`, tightly packed as std430 lays it out.
pub(crate) const VEC4_SIZE: u32 = VEC4_FLOATS * F32_SIZE;

/// Bytes of a `mat4`: one `vec4` per column, one column per homogeneous coordinate.
pub(crate) const MAT4_SIZE: u32 = VEC4_FLOATS * VEC4_SIZE;

/// Byte offset of the fog distances inside the push constants, right after the matrix.
pub(crate) const FOG_OFFSET: u32 = MAT4_SIZE;

/// Byte offset of the fog colour inside the push constants, right after the distances.
pub(crate) const FOG_COLOR_OFFSET: u32 = FOG_OFFSET + VEC4_SIZE;

/// Size of the push constants, see the table in the module docs: the matrix, the fog
/// distances and the fog colour.
pub(crate) const PUSH_CONSTANT_SIZE: u32 = FOG_COLOR_OFFSET + VEC4_SIZE;

// Staying within the guaranteed size means no capability check is needed.
const _: () = assert!(PUSH_CONSTANT_SIZE <= GUARANTEED_PUSH_CONSTANT_SIZE);

/// Binding of the block texture array in set [`RESOURCE_SET`].
pub(crate) const BLOCK_TEXTURES_BINDING: u32 = 0;

/// Binding of the block textures' sampler in set [`RESOURCE_SET`].
pub(crate) const BLOCK_SAMPLER_BINDING: u32 = 1;

/// Binding of the mesh pool, the packed quads, in set [`RESOURCE_SET`].
pub(crate) const QUADS_BINDING: u32 = 2;

/// Binding of the per-draw entries in set [`RESOURCE_SET`].
pub(crate) const DRAWS_BINDING: u32 = 3;

/// Every descriptor resource, matching the table in the module docs.
pub(crate) const RESOURCES: [ResourceBinding; 4] = [
    ResourceBinding {
        set: RESOURCE_SET,
        binding: BLOCK_TEXTURES_BINDING,
        kind: ResourceKind::SampledImage2DArray,
        stages: &[Stage::Fragment],
    },
    ResourceBinding {
        set: RESOURCE_SET,
        binding: BLOCK_SAMPLER_BINDING,
        kind: ResourceKind::Sampler,
        stages: &[Stage::Fragment],
    },
    ResourceBinding {
        set: RESOURCE_SET,
        binding: QUADS_BINDING,
        kind: ResourceKind::StorageBuffer,
        stages: &[Stage::Vertex],
    },
    ResourceBinding {
        set: RESOURCE_SET,
        binding: DRAWS_BINDING,
        kind: ResourceKind::StorageBuffer,
        stages: &[Stage::Vertex],
    },
];

/// The chunk pipeline's interface, as the module docs describe it.
pub(crate) const INTERFACE: PipelineInterface = PipelineInterface {
    vertex_stride: 0,
    attributes: &[],
    push_constants: PushConstants {
        // The vertex stage places the corners, the fragment stage fogs them.
        stages: &[Stage::Vertex, Stage::Fragment],
        size: PUSH_CONSTANT_SIZE,
    },
    resources: &RESOURCES,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_are_no_vertex_inputs() {
        assert_eq!(INTERFACE.vertex_stride, 0);
        assert!(INTERFACE.attributes.is_empty());
    }

    #[test]
    fn push_constants_are_a_matrix_then_two_vec4s() {
        assert_eq!(FOG_OFFSET, 64);
        assert_eq!(FOG_COLOR_OFFSET, 80);
        assert_eq!(PUSH_CONSTANT_SIZE, 96);
    }

    #[test]
    fn both_stages_read_the_push_constants() {
        let push = INTERFACE.push_constants;
        assert!(push.visible_to(Stage::Vertex) && push.visible_to(Stage::Fragment));
        assert_eq!(push.stage_names(), "vertex and fragment");
    }

    #[test]
    fn textures_for_the_fragment_stage_then_buffers_for_the_vertex_stage() {
        let [image, sampler, quads, draws] = RESOURCES;
        assert_eq!((image.set, image.binding), (0, 0));
        assert_eq!(image.kind, ResourceKind::SampledImage2DArray);
        assert_eq!((sampler.set, sampler.binding), (0, 1));
        assert_eq!(sampler.kind, ResourceKind::Sampler);
        assert!(
            [image, sampler]
                .iter()
                .all(|r| r.stages == [Stage::Fragment])
        );
        assert_eq!((quads.set, quads.binding), (0, 2));
        assert_eq!((draws.set, draws.binding), (0, 3));
        for buffer in [quads, draws] {
            assert_eq!(buffer.kind, ResourceKind::StorageBuffer);
            assert_eq!(buffer.stages, [Stage::Vertex]);
        }
    }
}
