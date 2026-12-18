#version 450
// Declares the texture its fragment stage samples and reads nothing of it, as
// a vertex stage does that shares its declarations with the fragment stage.
layout(set = 0, binding = 0) uniform sampler2D tex;
layout(location = 0) in vec3 position;
layout(location = 1) in vec4 color;
layout(location = 0) out vec4 v_color;
void main() {
    gl_Position = vec4(position, 1.0);
    v_color = color;
}
