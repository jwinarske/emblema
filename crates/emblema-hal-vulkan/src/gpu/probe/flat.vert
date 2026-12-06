#version 450
// A position and a color per vertex, passed through.
layout(location = 0) in vec3 position;
layout(location = 1) in vec4 color;
layout(location = 0) out vec4 v_color;
void main() {
    gl_Position = vec4(position, 1.0);
    v_color = color;
}
