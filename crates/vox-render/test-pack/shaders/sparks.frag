#version 450

// Test pack (vox-render tests only): a warm round glow, added to what is behind it.

layout(location = 0) in vec2 v_corner;
layout(location = 0) out vec4 out_color;

const vec3 GLOW = vec3(1.0, 0.8, 0.3);

void main() {
    float glow = clamp(1.0 - length(v_corner), 0.0, 1.0);
    out_color = vec4(GLOW * glow, 1.0);
}
