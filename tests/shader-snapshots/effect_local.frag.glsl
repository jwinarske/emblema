#version 300 es

precision highp float;
precision highp int;

struct Paint {
    vec4 stops[4];
    vec4 offsets;
    vec4 geometry;
    vec4 to_local[3];
    vec4 params;
    vec4 recolor[4];
    vec4 filter_offset;
    vec4 filter_params;
};
struct VertexOutput {
    vec4 position;
    vec3 clip;
    vec2 uv;
    vec4 tint;
    vec2 local;
};
layout(std140) uniform Paint_block_0Fragment { Paint _group_1_binding_0_fs; };

smooth in vec3 _vs2fs_location0;
smooth in vec2 _vs2fs_location1;
smooth in vec4 _vs2fs_location2;
smooth in vec2 _vs2fs_location3;
layout(location = 0) out vec4 _fs2p_location0;

void main() {
    VertexOutput in_ = VertexOutput(gl_FragCoord, _vs2fs_location0, _vs2fs_location1, _vs2fs_location2, _vs2fs_location3);
    vec2 local = vec2(0.0);
    local = in_.local;
    vec2 _e3 = local;
    float _e7 = _group_1_binding_0_fs.geometry.x;
    vec2 ramp = clamp((_e3 / vec2(_e7)), vec2(0.0), vec2(1.0));
    _fs2p_location0 = vec4(ramp, 0.0, 1.0);
    return;
}

