#version 450
// textured.frag's block, its tint's x the layer sampled.
layout(set = 0, binding = 0) uniform Info {
    vec4 tint;
    vec4 offset_scale;
} info;
// Combined, as impellerc compiles a sampler2DArray.
layout(set = 0, binding = 1) uniform sampler2DArray tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 out_color;
void main() {
    out_color = texture(tex, vec3(v_uv, info.tint.x));
}
