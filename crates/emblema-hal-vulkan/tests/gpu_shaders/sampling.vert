#version 450
// textured.vert, and binding 1 sampled as a sampler2D here too: a stage
// that disagrees with array.frag about the binding's shape.
layout(set = 0, binding = 0) uniform Info {
    vec4 tint;
    vec4 offset_scale;
} info;
layout(set = 0, binding = 1) uniform sampler2D tex;
layout(location = 0) in vec2 position;
layout(location = 1) in vec2 uv;
layout(location = 0) out vec2 v_uv;
void main() {
    float lift = textureLod(tex, uv, 0.0).a * 0.0;
    gl_Position = vec4(position * info.offset_scale.zw + info.offset_scale.xy, lift, 1.0);
    v_uv = uv;
}
