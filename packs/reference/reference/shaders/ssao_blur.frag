#version 450

// Reference pack, effect `ssao`, second post pass: smooths the occlusion of `ssao.frag`. That
// pass darkened the picture by its grainy factor and kept the factor in alpha; this one takes the
// factor back out and darkens by the factor averaged over 4 x 4 pixels, which holds each of the
// 16 sample turns once, so the grain cancels.

layout(set = 1, binding = 2) uniform texture2D previous;
layout(set = 1, binding = 5) uniform sampler linear_clamp;
layout(set = 1, binding = 0, std140) uniform Engine {
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
    vec4 camera;
    vec4 sun;
    // Width, height, 1 / width, 1 / height.
    vec4 resolution;
} engine;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 out_color;

// Four linear taps half-way between pixel centres, in pixels from this pixel's centre: each
// averages 2 x 2 pixels, together the 4 x 4 block from -2 to +1.
const vec2 TAPS[4] = vec2[4](vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(-1.0, 1.0), vec2(1.0, 1.0));
// The half-pixel shift that centres the four taps on that block.
const vec2 TAP_SHIFT = vec2(-0.5, -0.5);
// The smallest factor divided by, against a division by zero. Contract with ssao.frag: it must
// stay below that pass's darkest factor 1 - STRENGTH (0.4), so it never clips a real factor
// after the 8-bit alpha rounds it (vox-game's reference_pack test checks this).
const float MIN_FACTOR = 0.25;

void main() {
    vec4 color = texelFetch(sampler2D(previous, linear_clamp), ivec2(gl_FragCoord.xy), 0);
    float smooth_ao = 0.0;
    for (int i = 0; i < TAPS.length(); i++) {
        vec2 uv = v_uv + (TAPS[i] + TAP_SHIFT) * engine.resolution.zw;
        smooth_ao += texture(sampler2D(previous, linear_clamp), uv).a;
    }
    smooth_ao /= float(TAPS.length());
    out_color = vec4(color.rgb / max(color.a, MIN_FACTOR) * smooth_ao, 1.0);
}
