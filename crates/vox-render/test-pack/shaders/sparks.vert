#version 450

// Test pack (vox-render tests only): one small screen-facing quad per instance on a world grid
// around the camera, bobbing with the time.

layout(set = 1, binding = 0, std140) uniform Engine {
    mat4 view_projection;
    mat4 inverse_view_projection;
    mat4 light_view_projection;
    vec4 camera;
    vec4 sun;
    vec4 resolution;
    vec4 fog;
    vec4 fog_color;
    vec4 time;
} engine;

layout(location = 0) out vec2 v_corner;

// Blocks between sparks, sparks per grid row, height above the camera, and the quad's half
// size in normalized device coordinates.
const float SPACING = 6.0;
const uint ROW = 8u;
const float HEIGHT = 2.0;
const float HALF_SIZE = 0.015;
const vec2 CORNERS[6] = vec2[6](
    vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0),
    vec2(-1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0)
);

void main() {
    uint spark = uint(gl_InstanceIndex);
    vec3 grid = vec3(float(spark % ROW), 0.0, float(spark / ROW)) - vec3(float(ROW) * 0.5, 0.0, float(ROW) * 0.5);
    vec3 anchor = floor(engine.camera.xyz / SPACING) * SPACING - engine.camera.xyz;
    vec3 center = anchor + grid * SPACING + vec3(0.0, HEIGHT + sin(engine.time.x + float(spark)), 0.0);
    vec4 clip = engine.view_projection * vec4(center, 1.0);
    vec2 corner = CORNERS[gl_VertexIndex % 6];
    // Keep the quad square on screen: scale x by height / width.
    clip.xy += corner * HALF_SIZE * clip.w * vec2(engine.resolution.y * engine.resolution.z, 1.0);
    gl_Position = clip;
    v_corner = corner;
}
