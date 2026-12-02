#version 450

// Reference pack, effect `ssao`: ambient occlusion from the depth buffer alone. The point under
// the pixel and its face normal are rebuilt from the depth; SSAO_SAMPLES points in the half
// sphere above the face are projected back to the screen and count as occluded where the
// terrain there lies in front of them. The picture is darkened by the result, and the result
// goes into alpha for the effect's second post pass, `ssao_blur.frag`, which smooths it.
//
// The sample pattern turns with a 4 x 4 pixel pattern, so a 4 x 4 blur averages all 16 turns and
// the noise vanishes; without the blur it shows as a fine grain.

layout(set = 1, binding = 0, std140) uniform Engine {
    // Camera-relative, as the chunk shaders draw.
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
    vec4 camera;
    vec4 sun;
    // Width, height, 1 / width, 1 / height.
    vec4 resolution;
    vec4 fog;
    vec4 fog_color;
    vec4 time;
    // x: near plane in blocks; y: 1 for reversed Z (0 is the far plane), 0 for standard.
    vec4 depth;
} engine;
layout(set = 1, binding = 2) uniform texture2D previous;
layout(set = 1, binding = 3) uniform texture2D scene_depth;
layout(set = 1, binding = 5) uniform sampler linear_clamp;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 out_color;

// The radius of the half sphere searched for occluders, in blocks: a block's corner darkens
// about one block of the floor next to it, as baked voxel occlusion does.
const float RADIUS = 1.0;
// The shortest sample distance as a part of RADIUS, so no sample sits on the face itself.
const float MIN_REACH = 0.15;
// An occluder must be this much nearer than the sample to count, in blocks: against the
// face counting itself through depth precision.
const float BIAS = 0.03;
// How dark full occlusion makes the picture: 1 - STRENGTH is the darkest factor. The floor
// also keeps the blur's division by the stored factor exact enough in 8 bits.
const float STRENGTH = 0.6;
// Beyond FADE_START blocks the occlusion fades out, gone by FADE_END: a block there covers a
// few pixels and the haze takes over. Pixels beyond FADE_END skip the search.
const float FADE_START = 64.0;
const float FADE_END = 96.0;
// The golden angle in radians: consecutive samples turn by it, so any count spreads evenly.
const float GOLDEN_ANGLE = 2.39996323;
const float TAU = 6.28318531;
// A 4 x 4 ordered (Bayer) pattern, 0..15: each pixel of a 4 x 4 block turns the samples by a
// different sixteenth of a turn.
const float BAYER[16] = float[16](0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0, 3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
const float BAYER_STEPS = 16.0;

ivec2 screen_size() {
    return ivec2(engine.resolution.xy);
}

// The stored depth at pixel `pixel`, clamped to the screen.
float stored_depth(ivec2 pixel) {
    return texelFetch(sampler2D(scene_depth, linear_clamp), clamp(pixel, ivec2(0), screen_size() - 1), 0).r;
}

// Whether a stored depth is the far plane: the sky.
bool is_sky(float depth) {
    return engine.depth.y > 0.5 ? depth <= 0.0 : depth >= 1.0;
}

// The camera-relative point at screen position `uv` (0..1 from the top-left) and stored depth.
vec3 point_at(vec2 uv, float depth) {
    vec4 point = engine.inverse_view_projection * vec4(uv * 2.0 - 1.0, depth, 1.0);
    return point.xyz / point.w;
}

vec3 point_at_pixel(ivec2 pixel) {
    return point_at((vec2(pixel) + 0.5) * engine.resolution.zw, stored_depth(pixel));
}

// The face normal at `pixel` (whose point is `center`): of the two neighbours on each axis the
// one on the same surface (nearer in depth) gives the slope, so edges do not bend it. Faces are
// axis-aligned blocks, so the normal snaps to the main axis, which removes the depth noise.
vec3 face_normal(ivec2 pixel, vec3 center) {
    vec3 left = point_at_pixel(pixel - ivec2(1, 0));
    vec3 right = point_at_pixel(pixel + ivec2(1, 0));
    vec3 up = point_at_pixel(pixel - ivec2(0, 1));
    vec3 down = point_at_pixel(pixel + ivec2(0, 1));
    vec3 dx = distance(right, center) < distance(left, center) ? right - center : center - left;
    vec3 dy = distance(down, center) < distance(up, center) ? down - center : center - up;
    vec3 n = cross(dx, dy);
    // A zero or NaN cross (both neighbours of an axis off the surface, e.g. at the sky) falls
    // back to the axis the view runs most along: the face seen head-on.
    vec3 a = abs(n);
    if (!(a.x + a.y + a.z > 0.0)) {
        a = abs(center);
    }
    vec3 axis = a.x > a.y && a.x > a.z ? vec3(1.0, 0.0, 0.0) : (a.y > a.z ? vec3(0.0, 1.0, 0.0) : vec3(0.0, 0.0, 1.0));
    // Facing the camera: the visible side.
    return dot(axis, center) > 0.0 ? -axis : axis;
}

// How much of the half sphere above `center` (normal `normal`) the terrain hides, 0..1.
float occlusion(vec3 center, vec3 normal, float turn) {
    // Two axes along the face: any vector not parallel to the axis-aligned normal will do.
    vec3 tangent = normal.y != 0.0 ? vec3(1.0, 0.0, 0.0) : vec3(0.0, 1.0, 0.0);
    vec3 bitangent = cross(normal, tangent);
    float center_distance = length(center);
    float hidden = 0.0;
    for (int i = 0; i < SSAO_SAMPLES; i++) {
        float f = (float(i) + 0.5) / float(SSAO_SAMPLES);
        float angle = float(i) * GOLDEN_ANGLE + turn * TAU;
        // Cosine-weighted directions over the half sphere; nearer samples weigh more, as
        // nearby terrain hides more of the sky.
        float spread = sqrt(f);
        vec3 direction = (tangent * cos(angle) + bitangent * sin(angle)) * spread + normal * sqrt(1.0 - f);
        float reach = RADIUS * mix(MIN_REACH, 1.0, fract(f + turn));
        vec3 sample_point = center + direction * reach;
        vec4 clip = engine.view_projection * vec4(sample_point, 1.0);
        // A sample behind the camera cannot be looked up.
        if (clip.w <= 0.0) {
            continue;
        }
        vec2 uv = clip.xy / clip.w * 0.5 + 0.5;
        float depth = stored_depth(ivec2(uv * engine.resolution.xy));
        if (is_sky(depth)) {
            continue;
        }
        float scene_distance = length(point_at(uv, depth));
        float sample_distance = length(sample_point);
        // Only occluders near the point count: an edge in front of it, with the point on the
        // floor behind, is not its corner and would draw a dark halo.
        float near = 1.0 - smoothstep(RADIUS, 2.0 * RADIUS, abs(center_distance - scene_distance));
        hidden += step(scene_distance, sample_distance - BIAS) * near;
    }
    return hidden / float(SSAO_SAMPLES);
}

void main() {
    ivec2 pixel = ivec2(gl_FragCoord.xy);
    vec4 color = texelFetch(sampler2D(previous, linear_clamp), pixel, 0);
    float depth = stored_depth(pixel);
    float ao = 1.0;
    if (!is_sky(depth)) {
        vec3 center = point_at(v_uv, depth);
        float fade = smoothstep(FADE_START, FADE_END, length(center));
        if (fade < 1.0) {
            float turn = BAYER[(pixel.y & 3) * 4 + (pixel.x & 3)] / BAYER_STEPS;
            float hidden = occlusion(center, face_normal(pixel, center), turn);
            ao = 1.0 - STRENGTH * hidden * (1.0 - fade);
        }
    }
    out_color = vec4(color.rgb * ao, ao);
}
