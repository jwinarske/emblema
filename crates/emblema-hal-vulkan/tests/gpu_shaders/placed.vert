#version 450
// A quad in the half of the target the texture at binding 0 says: the right
// where its last texel's red is over a half, and the left otherwise. What
// decides where the geometry lands is read in the vertex stage, so a device
// that bins geometry apart from drawing it reads it twice.
layout(set = 0, binding = 0) uniform sampler2D tex;
layout(location = 0) in vec3 position;
layout(location = 1) in vec4 color;
layout(location = 0) out vec4 v_color;
void main() {
    ivec2 last = textureSize(tex, 0) - 1;
    float side = texelFetch(tex, last, 0).r > 0.5 ? 0.5 : -0.5;
    gl_Position = vec4(position.x * 0.5 + side, position.yz, 1.0);
    v_color = color;
}
