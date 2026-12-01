#version 450
layout(set = 0, binding = 0) uniform Info {
    vec4 tint;
    vec4 offset_scale;
} info;
// Combined, as impellerc compiles a sampler2D.
layout(set = 0, binding = 1) uniform sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 out_color;
void main() {
    out_color = texture(tex, v_uv) * info.tint;
}
