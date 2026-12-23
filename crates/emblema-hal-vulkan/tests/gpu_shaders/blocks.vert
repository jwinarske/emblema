#version 450
// A quad placed by a block of its own, at a binding after the fragment
// stage's: two uniform blocks in one set, each read by one stage.
layout(set = 0, binding = 2) uniform Place {
    vec4 offset_scale;
} place;
layout(location = 0) in vec2 position;
layout(location = 1) in vec2 uv;
void main() {
    gl_Position = vec4(position * place.offset_scale.zw + place.offset_scale.xy, 0.0, 1.0);
}
