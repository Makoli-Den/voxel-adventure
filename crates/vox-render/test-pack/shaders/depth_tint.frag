#version 450

// Test pack (vox-render tests only): tints far pixels red by the distance read back from the
// depth buffer (the scene_depth need) and the near plane in Frame::depth.

layout(set = 1, binding = 0, std140) uniform Engine {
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
} engine;
layout(set = 1, binding = 2) uniform texture2D previous;
layout(set = 1, binding = 3) uniform texture2D scene_depth;
layout(set = 1, binding = 5) uniform sampler linear_clamp;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 out_color;

// Blocks at which the tint is full, and the tint colour.
const float TINT_DISTANCE = 256.0;
const vec3 TINT = vec3(1.0, 0.55, 0.55);
// Keeps the division finite at the far plane.
const float MIN_DEPTH = 1e-7;

void main() {
    float stored = texelFetch(sampler2D(scene_depth, linear_clamp), ivec2(v_uv * engine.resolution.xy), 0).r;
    // Near over the depth that grows towards the camera: about the distance in blocks.
    float closeness = engine.depth.y > 0.5 ? stored : 1.0 - stored;
    float distance = engine.depth.x / max(closeness, MIN_DEPTH);
    vec3 color = texture(sampler2D(previous, linear_clamp), v_uv).rgb;
    out_color = vec4(mix(color, color * TINT, clamp(distance / TINT_DISTANCE, 0.0, 1.0)), 1.0);
}
