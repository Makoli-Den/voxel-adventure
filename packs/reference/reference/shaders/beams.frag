#version 450

// Reference pack, effect `beams`: the light of one shaft (beams.vert), added to the picture where
// the shadow map says the air is sunlit. Soft across and towards both ends, so no quad edge shows.

layout(set = 1, binding = 0, std140) uniform Engine {
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
} engine;
layout(set = 1, binding = 4) uniform texture2D shadow_map;
layout(set = 1, binding = 6) uniform samplerShadow shadow_compare;

layout(location = 0) in vec2 v_corner;
layout(location = 1) flat in float v_strength;
layout(location = 2) in vec3 v_offset;
layout(location = 0) out vec4 out_color;

// Warm sunlight, and how much one shaft at full strength adds (gamma space, as the engine
// draws): faint, since several shafts overlap along a gap.
const vec3 BEAM_COLOR = vec3(1.0, 0.86, 0.62);
const float BEAM_GAIN = 0.05;

// v_corner.y * (1 - v_corner.y) peaks at 1/4 in the middle of the shaft; this scales the peak
// to 1, so the shaft is full strength half-way and fades to 0 at both ends.
const float PEAK_NORMALISER = 4.0;

void main() {
    vec4 clip = engine.light_view_projection * vec4(v_offset, 1.0);
    vec3 ndc = clip.xyz / clip.w;
    float lit = texture(sampler2DShadow(shadow_map, shadow_compare), vec3(ndc.xy * 0.5 + 0.5, clamp(ndc.z, 0.0, 1.0)));
    float across = 1.0 - v_corner.x * v_corner.x;
    float along = PEAK_NORMALISER * v_corner.y * (1.0 - v_corner.y);
    out_color = vec4(BEAM_COLOR * (BEAM_GAIN * v_strength * lit * across * along), 0.0);
}
