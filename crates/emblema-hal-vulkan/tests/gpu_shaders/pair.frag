#version 450
// The same color to each of two attachments.
layout(location = 0) in vec4 v_color;
layout(location = 0) out vec4 out_first;
layout(location = 1) out vec4 out_second;
void main() {
    out_first = v_color;
    out_second = v_color;
}
