#version 450

// Test pack (vox-render tests only): places chunk quads like the built-in chunk.vert, but with
// the sun's matrix, for the depth-only shadow pass.

layout(set = 0, binding = 2) readonly buffer Quads {
    uvec2 quads[];
};
struct Draw {
    vec4 origin;
    vec4 cell;
};
layout(set = 0, binding = 3) readonly buffer Draws {
    Draw draws[];
};
layout(set = 1, binding = 0, std140) uniform Engine {
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
} engine;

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
const vec3 FACE_CORNERS[24] = vec3[24](
    vec3(1.0, 0.0, 0.0), vec3(1.0, 1.0, 0.0), vec3(1.0, 1.0, 1.0), vec3(1.0, 0.0, 1.0),
    vec3(0.0, 0.0, 0.0), vec3(0.0, 0.0, 1.0), vec3(0.0, 1.0, 1.0), vec3(0.0, 1.0, 0.0),
    vec3(0.0, 1.0, 0.0), vec3(0.0, 1.0, 1.0), vec3(1.0, 1.0, 1.0), vec3(1.0, 1.0, 0.0),
    vec3(0.0, 0.0, 0.0), vec3(1.0, 0.0, 0.0), vec3(1.0, 0.0, 1.0), vec3(0.0, 0.0, 1.0),
    vec3(0.0, 0.0, 1.0), vec3(1.0, 0.0, 1.0), vec3(1.0, 1.0, 1.0), vec3(0.0, 1.0, 1.0),
    vec3(0.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0), vec3(1.0, 1.0, 0.0), vec3(1.0, 0.0, 0.0)
);

void main() {
    uvec2 quad = quads[uint(gl_VertexIndex) >> 2];
    uint corner = uint(gl_VertexIndex) & 3u;
    Draw draw = draws[gl_InstanceIndex];
    uvec3 cell = uvec3(quad.x, quad.x >> 5, quad.x >> 10) & 31u;
    uint face = min((quad.x >> 25) & 7u, 5u);
    float width = float((quad.x >> 15) & 31u);
    float height = float((quad.x >> 20) & 31u);
    vec3 size = vec3(1.0) + width * abs(FACE_U[face]) + height * abs(FACE_V[face]);
    vec3 position = vec3(cell) + FACE_CORNERS[face * 4u + corner] * size;
    vec3 offset = position * draw.cell.xyz + draw.origin.xyz;
    gl_Position = engine.light_view_projection * vec4(offset, 1.0);
}
