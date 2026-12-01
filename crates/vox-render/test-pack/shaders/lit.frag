#version 450

// Test pack (vox-render tests only): the built-in chunk.frag, darkened by SHADOW_DARKNESS (a
// pack option as a #define) where the shadow map hides the sun.

layout(push_constant) uniform Push {
    mat4 view_projection;
    vec4 fog;
    vec4 fog_color;
} push;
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

// Depth the receiver may lie behind the caster and still count as lit: against acne.
const float SHADOW_BIAS = 0.003;

float fog_amount(float distance) {
    float t = clamp((distance - push.fog.x) * push.fog.z, 0.0, 1.0);
    float edge = t * t * (3.0 - 2.0 * t);
    float haze = 1.0 - exp2(-distance * distance * push.fog.w);
    return 1.0 - (1.0 - haze) * (1.0 - edge);
}

float sunlight() {
    vec4 clip = engine.light_view_projection * vec4(v_offset, 1.0);
    vec3 ndc = clip.xyz / clip.w;
    vec2 uv = ndc.xy * 0.5 + 0.5;
    return texture(sampler2DShadow(shadow_map, shadow_compare), vec3(uv, ndc.z - SHADOW_BIAS));
}

void main() {
    vec3 texel = texture(sampler2DArray(block_textures, block_sampler), vec3(v_uv, float(v_layer))).rgb;
    float light = mix(1.0 - SHADOW_DARKNESS, 1.0, sunlight());
    vec3 color = mix(texel * v_shade * light, push.fog_color.rgb, fog_amount(length(v_offset)));
    out_color = vec4(color, 1.0);
}
