#version 450

// Reference pack, effect `beams`: shafts of sunlight after Vercidium's plane method
// (docs/research/vercidium-videos.md, decision 0021 point 8). Each instance is a long thin quad
// along the sun's direction through a point in the air, turned about that axis to face the
// camera. Sixteen points around the quad are looked up in the shadow map; the quad shows only
// where they are partly lit (most at half), so it marks the edge of a shadow: light falling
// through a gap in the leaves or past a cliff. Fully lit or fully shadowed quads collapse to
// nothing and cost no pixels. beams.frag then keeps only the lit part of the quad.
//
// The quads sit on a world grid around the camera, one per cell, at a hashed point of the cell,
// so a quad stays put while the camera moves and needs no averaging over frames (his version
// averages each quad's opacity over a second on the CPU, which needs transform feedback). Quads
// near the grid's edge fade, so cells entering the grid do not pop.

layout(set = 1, binding = 0, std140) uniform Engine {
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
    // xyz: camera position in blocks, each axis wrapped to 0..4096.
    vec4 camera;
    // xyz: unit direction towards the sun; w: time of day.
    vec4 sun;
} engine;
layout(set = 1, binding = 4) uniform texture2D shadow_map;
layout(set = 1, binding = 6) uniform samplerShadow shadow_compare;

// Corner of the quad: x across (-1..1), y along from the end away from the sun (0) to the end
// towards it (1).
layout(location = 0) out vec2 v_corner;
// The quad's brightness: partly-lit opacity times the fades.
layout(location = 1) flat out float v_strength;
// The point relative to the camera, for the shadow lookup per pixel.
layout(location = 2) out vec3 v_offset;

// The grid: cells of CELL blocks, GRID_X x GRID_Y x GRID_Z cells around the camera (160 x 64 x
// 160 blocks), GRID_BELOW of the layers under it, since shafts fall to the ground the player
// looks down on. The instance count in pack.json is their product (20 * 8 * 20 = 3200). CELL
// divides the camera's wrap of 4096 blocks, so the grid does not jump where the position wraps.
const float CELL = 8.0;
const int GRID_X = 20;
const int GRID_Y = 8;
const int GRID_Z = 20;
const int GRID_BELOW = 6;
// A shaft's length along the sun's direction (centred on its point) and its width, in blocks.
const float LENGTH = 32.0;
const float WIDTH = 2.5;
// The shadow-map points: SAMPLES_ALONG x SAMPLES_ACROSS (16, as in his method), spread over
// SAMPLE_SPREAD times the quad's width, so a shadow edge beside the quad counts too.
const int SAMPLES_ALONG = 4;
const int SAMPLES_ACROSS = 4;
const float SAMPLE_SPREAD = 2.0;
// Below this partly-lit opacity a quad is dropped: it would add less than a colour step.
const float MIN_OPACITY = 0.05;
// Quads closer to the camera than NEAR_FADE blocks fade out, so none fills the screen.
const float NEAR_FADE = 8.0;
// From this part of the grid's half size on, quads fade out towards its edge.
const float EDGE_FADE_START = 0.6;
// Quads fade out between these parts of the shadow map's half width: outside the map every
// point reads lit, so a quad across its edge would look partly lit and move with the map.
const float MAP_FADE_START = 0.5;
const float MAP_FADE_END = 0.75;
// Where a collapsed quad's vertices go: outside the clip volume (w = 1, x beyond 1).
const vec4 NOWHERE = vec4(2.0, 2.0, 2.0, 1.0);
const vec2 CORNERS[6] = vec2[6](
    vec2(-1.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
    vec2(-1.0, 0.0), vec2(1.0, 1.0), vec2(-1.0, 1.0)
);

// A hash of a whole-number cell to three values in 0..1: "Hash without Sine" by David Hoskins
// (hash33, MIT licence, https://www.shadertoy.com/view/4djSRW), with its constants.
vec3 hash33(vec3 p) {
    p = fract(p * vec3(0.1031, 0.1030, 0.0973));
    p += dot(p, p.yxz + 33.33);
    return fract((p.xxy + p.yxx) * p.zyx);
}

// The part of the sunlight that reaches camera-relative `offset`, 0..1, from the shadow map;
// textureLod, since a vertex shader has no derivatives to pick a level with.
float lit(vec3 offset) {
    vec4 clip = engine.light_view_projection * vec4(offset, 1.0);
    vec3 ndc = clip.xyz / clip.w;
    return textureLod(sampler2DShadow(shadow_map, shadow_compare), vec3(ndc.xy * 0.5 + 0.5, clamp(ndc.z, 0.0, 1.0)), 0.0);
}

void main() {
    // naga reads the instance index as unsigned.
    int instance = int(gl_InstanceIndex);
    ivec3 index = ivec3(instance % GRID_X, (instance / GRID_X) % GRID_Y, instance / (GRID_X * GRID_Y));
    vec3 half_grid = vec3(GRID_X, GRID_Y, GRID_Z) * 0.5;
    // The camera's cell, in whole cells of the (wrapped) world position.
    vec3 camera_cell = floor(engine.camera.xyz / CELL);
    vec3 first = vec3(floor(half_grid.x), float(GRID_BELOW), floor(half_grid.z));
    vec3 cell = camera_cell + vec3(index) - first;
    // The shaft's centre: a hashed point of its cell, relative to the camera.
    vec3 center = (cell + hash33(cell)) * CELL - engine.camera.xyz;
    vec3 sun = engine.sun.xyz;

    // Across the shaft and square to the view: the quad faces the camera.
    vec3 across = cross(sun, center);
    float across_length = length(across);
    across = across_length > 0.0 ? across / across_length : vec3(1.0, 0.0, 0.0);

    // Partly lit: 4 f (1 - f) peaks at 1 when half the points are lit and is 0 for none or all.
    float lit_sum = 0.0;
    for (int i = 0; i < SAMPLES_ALONG; i++) {
        for (int j = 0; j < SAMPLES_ACROSS; j++) {
            float along = ((float(i) + 0.5) / float(SAMPLES_ALONG) - 0.5) * LENGTH;
            float side = ((float(j) + 0.5) / float(SAMPLES_ACROSS) - 0.5) * WIDTH * SAMPLE_SPREAD;
            lit_sum += lit(center + sun * along + across * side);
        }
    }
    float f = lit_sum / float(SAMPLES_ALONG * SAMPLES_ACROSS);
    float opacity = 4.0 * f * (1.0 - f);

    // Fades towards the grid's sides only; the camera is not in the middle of its height.
    vec2 from_middle = abs(vec2(index.xz) + 0.5 - half_grid.xz) / half_grid.xz;
    float edge = 1.0 - smoothstep(EDGE_FADE_START, 1.0, max(from_middle.x, from_middle.y));
    float near = smoothstep(0.0, NEAR_FADE, length(center));
    vec4 map_clip = engine.light_view_projection * vec4(center, 1.0);
    vec2 map_ndc = abs(map_clip.xy / map_clip.w);
    float in_map = 1.0 - smoothstep(MAP_FADE_START, MAP_FADE_END, max(map_ndc.x, map_ndc.y));
    // Above the horizon only.
    float strength = opacity * edge * near * in_map * step(0.0, sun.y);

    vec2 corner = CORNERS[gl_VertexIndex % 6];
    vec3 position = center + sun * ((corner.y - 0.5) * LENGTH) + across * (corner.x * WIDTH * 0.5);
    gl_Position = strength < MIN_OPACITY ? NOWHERE : engine.view_projection * vec4(position, 1.0);
    v_corner = corner;
    v_strength = strength;
    v_offset = position;
}
