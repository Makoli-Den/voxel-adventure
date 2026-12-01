#version 450

// Chunk vertices: reads its packed quad from the mesh pool, places the corner relative to the
// camera with the camera matrix, derives the texture coordinates from the position and hands
// the offset from the camera to the fragment shader for the fog. Vulkan clip space: x right,
// y down, depth 0..1.

// The layout is fixed by the renderer (vox-render's interface/chunk.rs). Everything is relative
// to the camera, so the numbers stay small far from the world origin. Pushed once per frame.
layout(push_constant) uniform Frame {
    // The camera's view-projection without its translation: the camera is at (0, 0, 0).
    mat4 view_projection;
    // x: fog start, y: fog end (blocks from the camera), z: 1 / (end - start), or 0 when
    // fog is off; w: 0. Used by the fragment shader.
    vec4 fog;
    // rgb: the fog colour, the same as the sky; a: 1. Used by the fragment shader.
    vec4 fog_color;
} frame;

// Every packed quad of every mesh (decision 0018). Word 0: cell x, y, z (5 bits each), width - 1
// (5 bits), height - 1 (5 bits), face index (3 bits); word 1: texture layer (16 bits), water
// depth in cells (6 bits, decision 0020).
layout(set = 0, binding = 2) readonly buffer Quads {
    uvec2 quads[];
};
// One entry per draw, chosen by gl_InstanceIndex. origin.xyz: the corner (0, 0, 0) of the mesh's
// chunk or tile relative to the camera, in blocks; cell.xyz: the size of one cell in blocks per
// axis (1.0 for a chunk; a level-of-detail tile's cells may differ per axis). Both w are 0.
struct Draw {
    vec4 origin;
    vec4 cell;
};
layout(set = 0, binding = 3) readonly buffer Draws {
    Draw draws[];
};

// Texture coordinates in blocks: one texture repeat per block (the sampler repeats).
layout(location = 0) out vec2 v_uv;
// The same on every corner of a quad, so it is not interpolated.
layout(location = 1) flat out uint v_layer;
layout(location = 2) out float v_shade;
// The corner relative to the camera in blocks; its length is the distance the fog fades by.
layout(location = 3) out vec3 v_offset;
// Water quads only (decision 0020): the water below the quad's top in blocks, the depth cells of
// word 1 bits 16..22 times the cell height; 63 cells means "deep". 0 for opaque quads. Read by
// water.frag, so a pack's chunk.vert must write it too.
layout(location = 4) flat out float v_water_depth;

// Per face (+X, -X, +Y, -Y, +Z, -Z): brightness, then the two tangent axes the position in
// blocks (from the mesh's corner) is projected on to get u and v.
//
// The top is brightest, the bottom darkest, and every side differs, so block edges read
// clearly without lighting.
//
// Texture u runs to the right and v downwards in the picture. Seen from outside, facing the
// face (looking along -normal; the world is right-handed with +Y up):
//   face  u axis  v axis  why
//   +X    -z      -y      the viewer's right is -z; v grows downwards, so sides stand upright
//   -X    +z      -y      the viewer's right is +z
//   +Y    +x      +z      seen from above with -z ahead on screen, the right is +x
//   -Y    +x      -z      seen from below with +z ahead on screen, the right is +x
//   +Z    +x      -y      the viewer's right is +x
//   -Z    -x      -y      the viewer's right is -x
// Nothing is mirrored because u x v = -normal for every face (right x down points into the
// face). The axes are applied to the position in blocks (cells times the cell size), so a
// texture repeats once per block at every level of detail: a greedy quad w cells wide on a
// level-2 tile spans 4 * w blocks and shows 4 * w repeats. Positions are relative to the
// tile's corner, which lies on a whole block, so the pattern lines up across chunk and tile
// borders of any level; negative coordinates are fine with repeat addressing.
// The unsigned axes are also the quad's width (u) and height (v) directions.
// vox-render's shader tests read these tables and check both properties.
const float FACE_SHADE[6] = float[6](0.80, 0.65, 1.00, 0.50, 0.90, 0.72);
const vec3 FACE_U[6] = vec3[6](
    vec3(0.0, 0.0, -1.0),
    vec3(0.0, 0.0, 1.0),
    vec3(1.0, 0.0, 0.0),
    vec3(1.0, 0.0, 0.0),
    vec3(1.0, 0.0, 0.0),
    vec3(-1.0, 0.0, 0.0)
);
const vec3 FACE_V[6] = vec3[6](
    vec3(0.0, -1.0, 0.0),
    vec3(0.0, -1.0, 0.0),
    vec3(0.0, 0.0, 1.0),
    vec3(0.0, 0.0, -1.0),
    vec3(0.0, -1.0, 0.0),
    vec3(0.0, -1.0, 0.0)
);
// The four corners of a one-cell quad of each face, counter-clockwise seen from outside, in the
// order the shared index buffer's two triangles (0, 1, 2) and (0, 2, 3) expect; the same table
// as vox_world's Face::corners, pinned by a test.
const vec3 FACE_CORNERS[24] = vec3[24](
    vec3(1.0, 0.0, 0.0), vec3(1.0, 1.0, 0.0), vec3(1.0, 1.0, 1.0), vec3(1.0, 0.0, 1.0),
    vec3(0.0, 0.0, 0.0), vec3(0.0, 0.0, 1.0), vec3(0.0, 1.0, 1.0), vec3(0.0, 1.0, 0.0),
    vec3(0.0, 1.0, 0.0), vec3(0.0, 1.0, 1.0), vec3(1.0, 1.0, 1.0), vec3(1.0, 1.0, 0.0),
    vec3(0.0, 0.0, 0.0), vec3(1.0, 0.0, 0.0), vec3(1.0, 0.0, 1.0), vec3(0.0, 0.0, 1.0),
    vec3(0.0, 0.0, 1.0), vec3(1.0, 0.0, 1.0), vec3(1.0, 1.0, 1.0), vec3(0.0, 1.0, 1.0),
    vec3(0.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0), vec3(1.0, 1.0, 0.0), vec3(1.0, 0.0, 0.0)
);

void main() {
    // Four vertices per quad: the shared index buffer counts them from the quad's first vertex.
    uvec2 quad = quads[uint(gl_VertexIndex) >> 2];
    uint corner = uint(gl_VertexIndex) & 3u;
    Draw draw = draws[gl_InstanceIndex];
    uvec3 cell = uvec3(quad.x, quad.x >> 5, quad.x >> 10) & 31u;
    uint face = min((quad.x >> 25) & 7u, 5u);
    float width = float((quad.x >> 15) & 31u);
    float height = float((quad.x >> 20) & 31u);
    vec3 size = vec3(1.0) + width * abs(FACE_U[face]) + height * abs(FACE_V[face]);
    vec3 position = vec3(cell) + FACE_CORNERS[face * 4u + corner] * size;
    // The corner in blocks from the mesh's origin; exact (small integers times powers of two).
    vec3 local = position * draw.cell.xyz;
    vec3 offset = local + draw.origin.xyz;
    gl_Position = frame.view_projection * vec4(offset, 1.0);
    v_offset = offset;
    v_uv = vec2(dot(local, FACE_U[face]), dot(local, FACE_V[face]));
    v_layer = quad.y & 65535u;
    v_shade = FACE_SHADE[face];
    v_water_depth = float((quad.y >> 16) & 63u) * draw.cell.y;
}
