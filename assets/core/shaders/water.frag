#version 450

// Water surfaces (decision 0020): the face's block texture, darkened by the face's shade and
// fogged like chunk.frag, blended over what lies behind with an alpha that grows with the water
// the view looks through. Shallow water shows the bed, deep or grazing water turns opaque.

// The same block as in chunk.vert; this stage reads the fog.
layout(push_constant) uniform Frame {
    mat4 view_projection;
    // x: edge fade start, y: edge fade end (blocks from the camera), z: 1 / (end - start),
    // or 0 when the edge fade is off; w: 1 / haze_half_distance^2, or 0 for no haze.
    vec4 fog;
    // rgb: the fog colour, the same as the sky; a: 1.
    vec4 fog_color;
} frame;

// The block textures, one layer per texture; the layout is fixed by the renderer
// (vox-render's interface/chunk.rs).
layout(set = 0, binding = 0) uniform texture2DArray block_textures;
layout(set = 0, binding = 1) uniform sampler block_sampler;

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in uint v_layer;
layout(location = 2) in float v_shade;
layout(location = 3) in vec3 v_offset;
// The water below the quad's top in blocks; 63 cells or more reads as opaque.
layout(location = 4) flat in float v_water_depth;

layout(location = 0) out vec4 out_color;

// The least alpha of a surface seen from above, so even the shallowest water shows.
const float SURFACE_ALPHA = 0.45;
// The light path through water, in blocks, that hides half of what lies behind it.
const float WATER_HALF_PATH = 4.0;
// The least sine of the view angle to the surface, so a grazing view gives a long but finite
// path instead of a division by zero.
const float MIN_SINE = 0.05;
// The alpha of a surface seen from below (from under water), where the depth below it does not
// apply.
const float UNDERSIDE_ALPHA = 0.5;

// The same fog as chunk.frag: the bed behind is fogged by the same distance, so far water fades
// into the sky like the land.
float fog_amount(float distance) {
    float t = clamp((distance - frame.fog.x) * frame.fog.z, 0.0, 1.0);
    float edge = t * t * (3.0 - 2.0 * t);
    float haze = 1.0 - exp2(-distance * distance * frame.fog.w);
    return 1.0 - (1.0 - haze) * (1.0 - edge);
}

// The alpha of a surface over `depth` blocks of water, seen along `offset` from the camera: the
// light path through a flat-bottomed column at that angle, turned into the part it hides. The
// offset is never zero: the near plane keeps every fragment away from the camera.
float water_alpha(float depth, vec3 offset) {
    float path = depth / max(abs(offset.y) / length(offset), MIN_SINE);
    return max(SURFACE_ALPHA, 1.0 - exp2(-path / WATER_HALF_PATH));
}

void main() {
    vec3 texel = texture(sampler2DArray(block_textures, block_sampler), vec3(v_uv, float(v_layer))).rgb;
    vec3 color = mix(texel * v_shade, frame.fog_color.rgb, fog_amount(length(v_offset)));
    float alpha = gl_FrontFacing ? water_alpha(v_water_depth, v_offset) : UNDERSIDE_ALPHA;
    out_color = vec4(color, alpha);
}
