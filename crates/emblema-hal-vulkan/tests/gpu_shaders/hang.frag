#version 450
// A fragment shader that never ends, for the opt-in test that makes a driver
// reset the GPU (tests/gpu_reset.rs). The vertices give an alpha of one, and
// nothing in the loop changes it; the compiler cannot know that, so the loop
// is kept, and the color it churns is the output, so it is not dead either.
layout(location = 0) in vec4 v_color;
layout(location = 0) out vec4 out_color;
void main() {
    vec4 c = v_color;
    while (v_color.a > 0.5) {
        c = fract(c * 1.618 + vec4(0.1));
    }
    out_color = c;
}
