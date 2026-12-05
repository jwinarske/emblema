#version 450
layout(set = 0, binding = 0) uniform Info {
    vec4 tint;
    vec4 offset_scale;
} info;
layout(set = 0, binding = 1) uniform samplerCube tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 out_color;
void main() {
    // Toward +X, across that face.
    out_color = texture(tex, vec3(1.0, v_uv * 2.0 - 1.0)) * info.tint;
}
