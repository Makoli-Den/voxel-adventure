#version 450

// Test pack (vox-render tests only): flat translucent water, darkened in shadow.

layout(set = 0, binding = 0) uniform texture2DArray block_textures;
layout(set = 0, binding = 1) uniform sampler block_sampler;
layout(set = 1, binding = 0, std140) uniform Engine {
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
} engine;
layout(set = 1, binding = 4) uniform texture2D shadow_map;
layout(set = 1, binding = 6) uniform samplerShadow shadow_compare;

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in uint v_layer;
layout(location = 2) in float v_shade;
layout(location = 3) in vec3 v_offset;

layout(location = 0) out vec4 out_color;

const float ALPHA = 0.6;

void main() {
    vec4 clip = engine.light_view_projection * vec4(v_offset, 1.0);
    vec3 ndc = clip.xyz / clip.w;
    float lit = texture(sampler2DShadow(shadow_map, shadow_compare), vec3(ndc.xy * 0.5 + 0.5, ndc.z));
    vec3 texel = texture(sampler2DArray(block_textures, block_sampler), vec3(v_uv, float(v_layer))).rgb;
    out_color = vec4(texel * v_shade * mix(1.0 - SHADOW_DARKNESS, 1.0, lit), ALPHA);
}
