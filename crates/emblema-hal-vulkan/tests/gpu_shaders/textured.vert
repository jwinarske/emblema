#version 450
// A quad placed by a uniform block both stages read.
layout(set = 0, binding = 0) uniform Info {
    vec4 tint;
    vec4 offset_scale;
} info;
layout(location = 0) in vec2 position;
layout(location = 1) in vec2 uv;
layout(location = 0) out vec2 v_uv;
void main() {
    gl_Position = vec4(position * info.offset_scale.zw + info.offset_scale.xy, 0.0, 1.0);
    v_uv = uv;
}
