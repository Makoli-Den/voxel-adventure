#version 450

// Reference pack, effect `sky`: water lit like the terrain (chunk_lit.frag, shadows included),
// with a glint of the sun on the surface, blended over what lies behind with the built-in depth-to-alpha rule
// (assets/core/shaders/water.frag).

layout(push_constant) uniform Frame {
    mat4 view_projection;
    // x: edge fade start, y: end (blocks), z: 1 / (end - start) or 0; w: 1 / haze half
    // distance squared or 0.
    vec4 fog;
    vec4 fog_color;
} frame;
layout(set = 0, binding = 0) uniform texture2DArray block_textures;
layout(set = 0, binding = 1) uniform sampler block_sampler;
layout(set = 1, binding = 0, std140) uniform Engine {
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
    vec4 camera;
    // xyz: unit direction towards the sun; w: time of day.
    vec4 sun;
} engine;

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in uint v_layer;
layout(location = 2) in float v_shade;
layout(location = 3) in vec3 v_offset;
// The water below the quad's top in blocks; 63 cells or more reads as opaque.
layout(location = 4) flat in float v_water_depth;

layout(location = 0) out vec4 out_color;

// The sun's reflection: how tight it is (a cosine power; high, since the surface is flat) and
// how bright.
const float GLINT_POWER = 180.0;
const float GLINT_STRENGTH = 0.9;
// The built-in water.frag's alpha rule, with its values.
const float SURFACE_ALPHA = 0.45;
const float WATER_HALF_PATH = 4.0;
const float MIN_SINE = 0.05;
const float UNDERSIDE_ALPHA = 0.5;

// BEGIN SKY COMMON. The same text in sky.frag, chunk_lit.frag and water_lit.frag (no #include in
// the engine's GLSL; vox-render's tests compare the three copies). Colours are gamma-space RGB, as
// the engine draws. "Height" is the sine of the sun's elevation: sun.y.

// The zenith by day, in the golden hour (deeper, as the light comes in low) and by night.
const vec3 ZENITH_DAY = vec3(0.25, 0.48, 0.86);
const vec3 ZENITH_GOLDEN = vec3(0.17, 0.29, 0.60);
const vec3 ZENITH_NIGHT = vec3(0.010, 0.018, 0.045);
// The horizon at night; by day it is the engine's fog colour, so the noon look keeps the
// built-in haze.
const vec3 HORIZON_NIGHT = vec3(0.045, 0.065, 0.12);
// The horizon at sunrise and sunset, under the sun and opposite it.
const vec3 DUSK_TOWARD_SUN = vec3(1.00, 0.55, 0.28);
const vec3 DUSK_AWAY_FROM_SUN = vec3(0.46, 0.42, 0.62);
// Sunlight high in the sky and near the horizon.
const vec3 SUN_HIGH = vec3(1.00, 0.95, 0.84);
const vec3 SUN_LOW = vec3(1.00, 0.56, 0.26);
// Sun heights: full night below NIGHT_HEIGHT (the sun about 7 degrees under the horizon), full
// day above DAY_HEIGHT (about 12 degrees up).
const float NIGHT_HEIGHT = -0.12;
const float DAY_HEIGHT = 0.20;
// The sun height over which the sunlight turns from low to high colour (about 30 degrees).
const float SUN_WARM_HEIGHT = 0.5;
// Half the width of the golden hour, in sun height around the horizon (about 20 degrees).
const float GOLDEN_WIDTH = 0.35;
// The glow around the sun: how tightly it gathers (a cosine power) and how strong it is by day
// and at sunset, when the low sun lights a wide band of haze.
const float GLOW_POWER = 12.0;
const float GLOW_DAY = 0.12;
const float GLOW_GOLDEN = 0.55;
// How fast the sky turns from the horizon colour to the zenith with the view's height (a power of
// the direction's y): by day a thin band (0.5), at sunset a tall one (1.5), since the low sun
// colours much of the sky.
const float HORIZON_BAND_DAY = 0.5;
const float HORIZON_BAND_GOLDEN = 1.5;
// The engine's fog.w (1 / haze half distance squared) above which the haze is not the open sky
// but a dense medium (under water, 12 blocks): then the engine's fog colour is kept as it is.
// The open-air haze has a half distance of thousands of blocks; 256 lies safely between.
const float DENSE_HAZE = 1.0 / (256.0 * 256.0);
// Keeps the horizontal direction finite when looking straight up or down.
const float MIN_FLAT = 1e-4;

// 0 at night, 1 by day.
float daylight(float height) {
    return smoothstep(NIGHT_HEIGHT, DAY_HEIGHT, height);
}

// 1 with the sun on the horizon, 0 outside the golden hour.
float golden_hour(float height) {
    return smoothstep(0.0, 1.0, 1.0 - abs(height) / GOLDEN_WIDTH);
}

// The colour of direct sunlight.
vec3 sun_color(float height) {
    return mix(SUN_LOW, SUN_HIGH, smoothstep(0.0, SUN_WARM_HEIGHT, height));
}

// The sky at the horizon in the direction `dir`: `day_horizon` by day, warm towards the sun and
// violet away from it around sunrise and sunset.
vec3 horizon_color(vec3 dir, vec3 sun, vec3 day_horizon) {
    vec3 color = mix(HORIZON_NIGHT, day_horizon, daylight(sun.y));
    vec2 flat_dir = dir.xz / max(length(dir.xz), MIN_FLAT);
    vec2 flat_sun = sun.xz / max(length(sun.xz), MIN_FLAT);
    float toward = dot(flat_dir, flat_sun) * 0.5 + 0.5;
    vec3 dusk = mix(DUSK_AWAY_FROM_SUN, DUSK_TOWARD_SUN, toward * toward);
    return mix(color, dusk, golden_hour(sun.y));
}

// The sky seen along the unit direction `dir`, without the sun disc. Below the horizon it is the
// horizon colour, so this is also the colour far terrain fades into.
vec3 sky_color(vec3 dir, vec3 sun, vec3 day_horizon) {
    vec3 zenith = mix(ZENITH_NIGHT, mix(ZENITH_DAY, ZENITH_GOLDEN, golden_hour(sun.y)), daylight(sun.y));
    float band = mix(HORIZON_BAND_DAY, HORIZON_BAND_GOLDEN, golden_hour(sun.y));
    vec3 color = mix(horizon_color(dir, sun, day_horizon), zenith, pow(clamp(dir.y, 0.0, 1.0), band));
    float glow = pow(max(dot(dir, sun), 0.0), GLOW_POWER);
    float strength = mix(GLOW_DAY, GLOW_GOLDEN, golden_hour(sun.y)) * daylight(sun.y);
    return color + sun_color(sun.y) * glow * strength;
}

// The light of the whole sky on a face open to it (linear, the squared colours the terrain
// shaders sum light in): cool by day, so shade reads blue against the warm sun; warmer and
// violet in the golden hour, when the sky around the low sun is bright.
const vec3 SKY_LIGHT_DAY = vec3(0.25, 0.31, 0.43);
const vec3 SKY_LIGHT_GOLDEN = vec3(0.27, 0.22, 0.30);
const vec3 SKY_LIGHT_NIGHT = vec3(0.030, 0.040, 0.075);
// Sunlight (linear) on a face square to the sun, as a factor of the squared sun colour. With
// SKY_LIGHT_DAY a sunlit top at noon comes out at about the built-in brightness.
const float SUN_STRENGTH = 0.85;
// The sunlight's gain at the horizon: a low sun meets the ground at a grazing angle, which alone
// would leave sunset land dull; the gain keeps its warm light visible (a look, not physics).
const float GOLDEN_SUN_GAIN = 1.8;

vec3 sun_light(float height) {
    vec3 color = sun_color(height);
    float gain = mix(1.0, GOLDEN_SUN_GAIN, golden_hour(height));
    return color * color * (SUN_STRENGTH * gain * daylight(height));
}

vec3 sky_light(float height) {
    vec3 light = mix(SKY_LIGHT_DAY, SKY_LIGHT_GOLDEN, golden_hour(height));
    return mix(SKY_LIGHT_NIGHT, light, daylight(height));
}

// The colour the haze fades into along `dir`: the sky, or the engine's colour in a dense medium.
vec3 haze_color(vec3 dir, vec3 sun, vec4 fog, vec3 fog_color) {
    return fog.w > DENSE_HAZE ? fog_color : sky_color(dir, sun, fog_color);
}
// END SKY COMMON

// BEGIN SHADOW COMMON. The same text in chunk_lit.frag and water_lit.frag (vox-render's tests
// compare the copies): the sunlight that reaches a point, from the shadow map of the effect
// `shadows`. Without that effect the engine binds a 1x1 "all lit" map and the identity matrix;
// the depth clamp below keeps every lookup lit then.
layout(set = 1, binding = 4) uniform texture2D shadow_map;
layout(set = 1, binding = 6) uniform samplerShadow shadow_compare;

// One shadow-map texel in blocks: the pack options `shadow_distance` and `shadow_resolution`,
// which the engine also builds the map from.
const float SHADOW_TEXEL = float(SHADOW_DISTANCE) / float(SHADOW_RESOLUTION);
// The map's depth range in blocks: the engine's sun matrix covers SHADOW_DISTANCE towards and
// away from the sun.
const float SHADOW_DEPTH_RANGE = 2.0 * float(SHADOW_DISTANCE);
// How far the receiver moves along its normal before the lookup, in texels: a face never
// shadows itself (acne) at any sun angle, and 1.5 texels stays well under a block.
const float SHADOW_NORMAL_OFFSET = 1.5;
// The depth steps of the engine's 16-bit (D16_UNORM) shadow map: 2^16.
const float SHADOW_DEPTH_STEPS = 65536.0;
// The largest `shadow_distance` the engine accepts (vox-render's SHADOW_DISTANCE_RANGE end).
const float SHADOW_DISTANCE_MAX = 512.0;
// How many depth steps of the map the bias covers: one for rounding, one for the slope.
const float SHADOW_BIAS_STEPS = 2.0;
// What a receiver may lie behind the stored depth and still count as lit, in blocks: the bias
// steps over the depth range of the largest shadow distance, so it holds for every
// `shadow_distance` (0.031 blocks).
const float SHADOW_BIAS_BLOCKS = SHADOW_BIAS_STEPS * 2.0 * SHADOW_DISTANCE_MAX / SHADOW_DEPTH_STEPS;
// The four taps around the point, in texels. Where the map filters linearly each tap already
// blends 2 x 2 texels, so the four cover a 3.5-texel square: a soft edge of about a fifth of a
// block at the default settings.
const vec2 SHADOW_TAPS[4] = vec2[4](vec2(-0.75, -0.75), vec2(0.75, -0.75), vec2(-0.75, 0.75), vec2(0.75, 0.75));
// From this part of the map's half width on, shadows fade out, so the shadowed area ends
// without a line.
const float SHADOW_FADE_START = 0.8;

// The part of the sunlight that reaches `offset` (camera-relative) on a face with `normal`:
// 1 lit, 0 in shadow.
float sunlight(vec3 offset, vec3 normal) {
    vec4 clip = engine.light_view_projection * vec4(offset + normal * (SHADOW_NORMAL_OFFSET * SHADOW_TEXEL), 1.0);
    vec3 ndc = clip.xyz / clip.w;
    vec2 uv = ndc.xy * 0.5 + 0.5;
    // The depth is clamped to the map's range: a point nearer the sun than the range is lit,
    // one beyond it is shadowed by the casters in the range.
    float depth = clamp(ndc.z - SHADOW_BIAS_BLOCKS / SHADOW_DEPTH_RANGE, 0.0, 1.0);
    float texel = 1.0 / float(SHADOW_RESOLUTION);
    float lit = 0.0;
    for (int i = 0; i < SHADOW_TAPS.length(); i++) {
        lit += texture(sampler2DShadow(shadow_map, shadow_compare), vec3(uv + SHADOW_TAPS[i] * texel, depth));
    }
    float edge = max(abs(ndc.x), abs(ndc.y));
    return mix(lit / float(SHADOW_TAPS.length()), 1.0, smoothstep(SHADOW_FADE_START, 1.0, edge));
}
// END SHADOW COMMON

float fog_amount(float distance) {
    float t = clamp((distance - frame.fog.x) * frame.fog.z, 0.0, 1.0);
    float edge = t * t * (3.0 - 2.0 * t);
    float haze = 1.0 - exp2(-distance * distance * frame.fog.w);
    return 1.0 - (1.0 - haze) * (1.0 - edge);
}

float water_alpha(float depth, vec3 offset) {
    float path = depth / max(abs(offset.y) / length(offset), MIN_SINE);
    return max(SURFACE_ALPHA, 1.0 - exp2(-path / WATER_HALF_PATH));
}

vec3 face_normal() {
    vec3 normal = normalize(cross(dFdx(v_offset), dFdy(v_offset)));
    return dot(normal, v_offset) > 0.0 ? -normal : normal;
}

void main() {
    vec3 texel = texture(sampler2DArray(block_textures, block_sampler), vec3(v_uv, float(v_layer))).rgb;
    vec3 sun = engine.sun.xyz;
    float day = daylight(sun.y);
    vec3 sun_rgb = sun_color(sun.y);
    vec3 normal = face_normal();
    float shadow = sunlight(v_offset, normal);
    float distance = length(v_offset);
    vec3 view = v_offset / distance;
    vec3 light = sky_light(sun.y) * v_shade
        + sun_light(sun.y) * max(dot(normal, sun), 0.0) * shadow;
    vec3 color = sqrt(texel * texel * light);
    float glint = pow(max(dot(reflect(view, normal), sun), 0.0), GLINT_POWER) * GLINT_STRENGTH * day * shadow;
    color += sun_rgb * glint;
    vec3 haze = haze_color(view, sun, frame.fog, frame.fog_color.rgb);
    color = mix(color, haze, fog_amount(distance));
    float alpha = gl_FrontFacing ? water_alpha(v_water_depth, v_offset) : UNDERSIDE_ALPHA;
    // The glint is light reflected off the top, so it shows even where the water is clear.
    out_color = vec4(color, max(alpha, glint));
}
