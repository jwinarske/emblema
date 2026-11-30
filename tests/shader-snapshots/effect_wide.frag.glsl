#version 300 es

precision highp float;
precision highp int;

struct Effect {
    vec4 floats[388];
};
struct VertexOutput {
    vec4 position;
    vec3 clip;
    vec2 uv;
    vec4 tint;
};
layout(std140) uniform Effect_block_0Fragment { Effect _group_1_binding_1_fs; };

smooth in vec3 _vs2fs_location0;
smooth in vec2 _vs2fs_location1;
smooth in vec4 _vs2fs_location2;
layout(location = 0) out vec4 _fs2p_location0;

void main() {
    VertexOutput in_ = VertexOutput(gl_FragCoord, _vs2fs_location0, _vs2fs_location1, _vs2fs_location2);
    vec3 clip = vec3(0.0);
    clip = in_.clip;
    float threshold = _group_1_binding_1_fs.floats[0].x;
    vec4 _e11 = _group_1_binding_1_fs.floats[1];
    vec4 _e15 = _group_1_binding_1_fs.floats[387];
    float _e17 = clip.x;
    float _e19 = clip.z;
    vec4 color = (((_e17 / _e19) < threshold) ? _e15 : _e11);
    _fs2p_location0 = vec4((color.xyz * color.w), color.w);
    return;
}

