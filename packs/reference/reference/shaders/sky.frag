#version 450

// Reference pack, effect `sky`: a sky gradient from the horizon to the zenith that follows the
// time of day, a warm glow around the sun and the sun disc. Drawn only where no terrain or
// water is. The horizon colour is the colour the terrain shaders fog into, so far land meets
// the sky without a seam.

layout(set = 1, binding = 0, std140) uniform Engine {
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
    vec4 camera;
    // xyz: unit direction towards the sun; w: time of day.
    vec4 sun;
    vec4 resolution;
    // As the chunk push block: w is 1 / haze half distance squared.
    vec4 fog;
    vec4 fog_color;
} engine;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 out_color;

// Any depth inside the view volume gives a point on the pixel's ray; only its direction counts.
const float RAY_DEPTH = 0.5;
// Cosine of the angle from the sun's centre to the disc's edge (about 0.8 degrees) and to the end
// of its soft rim: a disc a little larger than the real sun reads better on a small screen.
const float SUN_DISC_EDGE = 0.99990;
const float SUN_DISC_RIM = 0.99970;
// How much brighter than the sun colour the disc is drawn; the result is clamped to white.
const float SUN_DISC_GAIN = 1.6;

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

void main() {
    vec4 point = engine.inverse_view_projection * vec4(v_uv * 2.0 - 1.0, RAY_DEPTH, 1.0);
    vec3 dir = normalize(point.xyz / point.w);
    vec3 sun = engine.sun.xyz;
    vec3 color = haze_color(dir, sun, engine.fog, engine.fog_color.rgb);
    // The disc only in open air: under water the haze hides it.
    float disc = smoothstep(SUN_DISC_RIM, SUN_DISC_EDGE, dot(dir, sun)) * step(engine.fog.w, DENSE_HAZE);
    color = mix(color, min(sun_color(sun.y) * SUN_DISC_GAIN, vec3(1.0)), disc);
    out_color = vec4(color, 1.0);
}
