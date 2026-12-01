#version 450

// Test pack (vox-render tests only): the previous result in grey.

layout(set = 1, binding = 2) uniform texture2D previous;
layout(set = 1, binding = 5) uniform sampler linear_clamp;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 out_color;

// Rec. 601 luma weights.
const vec3 LUMA = vec3(0.299, 0.587, 0.114);

void main() {
    vec3 color = texture(sampler2D(previous, linear_clamp), v_uv).rgb;
    out_color = vec4(vec3(dot(color, LUMA)), 1.0);
}
