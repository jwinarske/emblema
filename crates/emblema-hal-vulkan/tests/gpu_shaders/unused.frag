#version 450
// A sampler declared and never read, beside a shadow sampler that is.
// For the module reader's unit test; never drawn with.
layout(set = 0, binding = 1) uniform sampler2D unused_tex;
layout(set = 0, binding = 2) uniform sampler2DShadow shadow;
layout(location = 0) out vec4 out_color;
void main() { out_color = vec4(texture(shadow, vec3(0.5))); }
