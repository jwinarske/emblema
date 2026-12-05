#version 450
// Every kind of sampler declaration the module reader sorts, for its unit
// test; never drawn with.
layout(set = 0, binding = 1) uniform sampler2D flat_one;
layout(set = 0, binding = 2) uniform sampler2DArray layers;
layout(set = 0, binding = 3) uniform samplerCube cube;
layout(set = 0, binding = 4) uniform sampler2D several[2];
layout(set = 0, binding = 5) uniform sampler3D volume;
layout(set = 1, binding = 6) uniform sampler2D other_set;
layout(set = 0, binding = 7) uniform texture2D image_alone;
layout(set = 0, binding = 8) uniform sampler sampler_alone;
layout(set = 0, binding = 9) uniform samplerCubeArray cubes;
layout(set = 0, binding = 10) uniform sampler2DMS samples;
layout(location = 0) out vec4 out_color;
void main() {
    out_color = texture(flat_one, vec2(0.5))
        + texture(layers, vec3(0.5))
        + texture(cube, vec3(1.0))
        + texture(several[1], vec2(0.5))
        + texture(volume, vec3(0.5))
        + texture(other_set, vec2(0.5))
        + texture(sampler2D(image_alone, sampler_alone), vec2(0.5))
        + texture(cubes, vec4(1.0))
        + texelFetch(samples, ivec2(0), 0);
}
