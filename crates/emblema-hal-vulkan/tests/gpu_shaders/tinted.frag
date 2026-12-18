#version 450
// The vertex's color times the texture's middle.
layout(set = 0, binding = 0) uniform sampler2D tex;
layout(location = 0) in vec4 v_color;
layout(location = 0) out vec4 color;
void main() {
    color = v_color * textureLod(tex, vec2(0.5), 0.0);
}
