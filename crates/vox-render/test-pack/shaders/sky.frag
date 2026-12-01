#version 450

// Test pack (vox-render tests only): a gradient from the fog colour at the horizon to a deep
// blue overhead, with a sun disc. Drawn only where no terrain or water is.

layout(set = 1, binding = 0, std140) uniform Engine {
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
    vec4 camera;
    vec4 sun;
    vec4 resolution;
    vec4 fog;
    vec4 fog_color;
} engine;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 out_color;

const vec3 ZENITH = vec3(0.10, 0.25, 0.60);
const vec3 SUN_COLOR = vec3(1.0, 0.95, 0.7);
// Cosine of the sun disc's edge and of where its glow starts.
const float SUN_EDGE = 0.998;
const float SUN_GLOW = 0.995;

void main() {
    vec4 point = engine.inverse_view_projection * vec4(v_uv * 2.0 - 1.0, 0.5, 1.0);
    vec3 direction = normalize(point.xyz / point.w);
    vec3 color = mix(engine.fog_color.rgb, ZENITH, sqrt(clamp(direction.y, 0.0, 1.0)));
    float sun = smoothstep(SUN_GLOW, SUN_EDGE, dot(direction, engine.sun.xyz));
    out_color = vec4(mix(color, SUN_COLOR, sun), 1.0);
}
