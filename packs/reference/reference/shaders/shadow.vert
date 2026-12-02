#version 450

// Reference pack, effect `shadows`: places the chunk quads exactly as the built-in chunk.vert
// does (assets/core/shaders/chunk.vert, decision 0018's packed quads), but through the sun's
// matrix, for the depth-only shadow pass. Only depth is written, so nothing else is passed on.

// Every packed quad of every mesh. Word 0: cell x, y, z (5 bits each), width - 1, height - 1
// (5 bits each), face index (3 bits).
layout(set = 0, binding = 2) readonly buffer Quads {
    uvec2 quads[];
};
// One entry per draw: origin.xyz is the mesh's corner relative to the camera, cell.xyz the size
// of one cell in blocks per axis.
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
    // The sun's orthographic matrix, camera-relative like the camera's.
    mat4 light_view_projection;
} engine;

// The built-in chunk.vert's tables (the order of its faces and corners); only the axes that
// size a greedy quad and the corners are needed here.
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
