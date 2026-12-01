#version 450

// Samples the face's block texture, darkens it by the face's shade and fades it into the
// fog colour with the distance from the camera. Opaque: no transparency or alpha test yet
// (decision 0013).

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

layout(location = 0) out vec4 out_color;

// How much of the colour the fog replaces: a haze that grows with the distance alone, combined
// with an edge fade that hides where the drawn terrain ends. The edge is smoothstep(start, end,
// distance), written with the pushed 1 / (end - start) so that an edge fade that is off (z = 0)
// gives 0 without a branch; the haze is half at its half distance and 0 when w is 0. The
// distance is radial (not the view depth), so turning the camera does not move the fog.
float fog_amount(float distance) {
    float t = clamp((distance - frame.fog.x) * frame.fog.z, 0.0, 1.0);
    float edge = t * t * (3.0 - 2.0 * t);
    float haze = 1.0 - exp2(-distance * distance * frame.fog.w);
    return 1.0 - (1.0 - haze) * (1.0 - edge);
}

void main() {
    vec3 texel = texture(sampler2DArray(block_textures, block_sampler), vec3(v_uv, float(v_layer))).rgb;
    vec3 color = mix(texel * v_shade, frame.fog_color.rgb, fog_amount(length(v_offset)));
    out_color = vec4(color, 1.0);
}
