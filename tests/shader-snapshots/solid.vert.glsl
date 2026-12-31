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
struct EffectMapping {
    vec4 skipped[13];
    vec4 to_local[3];
};
const bool IMAGES = true;
const bool MESHES = true;
const bool SHAPES = true;
const bool PASSES = true;
const bool GRADIENTS = true;
const bool PLAIN_IMAGES = false;
const bool ONE_COLOR = false;
const bool PLACED = true;
const bool FILTERS = true;
const bool TINT_BLENDS = true;
const bool DST_READ = true;
const bool DST_SAMPLED = false;
const int DST_MODE = 32;
const int STOPS = 4;

layout(std140) uniform EffectMapping_block_0Vertex { EffectMapping _group_1_binding_0_vs; };

layout(location = 0) in vec3 _p2vs_location0;
layout(location = 1) in vec2 _p2vs_location1;
layout(location = 2) in vec4 _p2vs_location2;
smooth out vec3 _vs2fs_location0;
smooth out vec2 _vs2fs_location1;
smooth out vec4 _vs2fs_location2;
smooth out vec2 _vs2fs_location3;

vec2 runtime_to_local(vec3 clip) {
    vec4 _e4 = _group_1_binding_0_vs.to_local[0];
    vec4 _e11 = _group_1_binding_0_vs.to_local[1];
    vec4 _e19 = _group_1_binding_0_vs.to_local[2];
    vec3 mapped = (((_e4.xyz * clip.x) + (_e11.xyz * clip.y)) + (_e19.xyz * clip.z));
    if ((abs(mapped.z) < 1e-20)) {
        return vec2(0.0);
    }
    return (mapped.xy / vec2(mapped.z));
}

vec2 tile_gradient(float t_1, float tile) {
    if (((tile > 0.5) && (tile < 1.5))) {
        return vec2((t_1 - floor(t_1)), 1.0);
    }
    if (((tile > 1.5) && (tile < 2.5))) {
        float inside = (((t_1 >= 0.0) && (t_1 <= 1.0)) ? 1.0 : 0.0);
        return vec2(clamp(t_1, 0.0, 1.0), inside);
    }
    if ((tile > 2.5)) {
        return vec2((1.0 - abs((1.0 - (t_1 - (2.0 * floor((t_1 * 0.5))))))), 1.0);
    }
    return vec2(clamp(t_1, 0.0, 1.0), 1.0);
}

float cubic_weight(float x) {
    float t_5 = abs(x);
    if ((t_5 < 1.0)) {
        return ((((((7.0 * t_5) + -12.0) * t_5) * t_5) + 5.3333335) / 6.0);
    }
    if ((t_5 < 2.0)) {
        return (((((((-2.3333333 * t_5) + 12.0) * t_5) + -20.0) * t_5) + 10.666667) / 6.0);
    }
    return 0.0;
}

float tile_axis(float t_3, float tile_1) {
    if (((tile_1 > 0.5) && (tile_1 < 1.5))) {
        return fract(t_3);
    }
    if ((tile_1 > 2.5)) {
        return (1.0 - abs((1.0 - (t_3 - (2.0 * floor((t_3 * 0.5)))))));
    }
    return clamp(t_3, 0.0, 1.0);
}

vec2 tile_uv(vec2 uv_3, vec2 tile_2) {
    float _e4 = tile_axis(uv_3.x, tile_2.x);
    float _e7 = tile_axis(uv_3.y, tile_2.y);
    return vec2(_e4, _e7);
}

bool decaled(vec2 uv_4, vec2 tile_3) {
    bvec2 decal = bvec2(greaterThan(tile_3, vec2(1.5)).x && lessThan(tile_3, vec2(2.5)).x, greaterThan(tile_3, vec2(1.5)).y && lessThan(tile_3, vec2(2.5)).y);
    bvec2 outside = bvec2(lessThan(uv_4, vec2(0.0)).x || greaterThan(uv_4, vec2(1.0)).x, lessThan(uv_4, vec2(0.0)).y || greaterThan(uv_4, vec2(1.0)).y);
    return any(bvec2(decal.x && outside.x, decal.y && outside.y));
}

float coverage_of(float distance_, float per_pixel, float width) {
    float inside_1 = clamp((0.5 - (distance_ / per_pixel)), 0.0, 1.0);
    if ((width <= 0.0)) {
        return inside_1;
    }
    float outer = clamp((0.5 - ((distance_ - (width * 0.5)) / per_pixel)), 0.0, 1.0);
    float inner = clamp((0.5 - ((distance_ + (width * 0.5)) / per_pixel)), 0.0, 1.0);
    return (outer - inner);
}

float rounded_rect_distance(vec2 point, vec2 half_size, float radius) {
    float r = 0.0;
    r = radius;
    float _e6 = r;
    vec2 q = ((abs(point) - half_size) + vec2(_e6));
    return ((min(max(q.x, q.y), 0.0) + length(max(q, vec2(0.0)))) - radius);
}

vec2 rounded_rect_normal(vec2 point_1, vec2 half_size_1, float radius_1) {
    float r_1 = 0.0;
    r_1 = radius_1;
    float _e6 = r_1;
    vec2 q_1 = ((abs(point_1) - half_size_1) + vec2(_e6));
    vec2 outside_1 = max(q_1, vec2(0.0));
    float reach = length(outside_1);
    vec2 nearer = ((q_1.x > q_1.y) ? vec2(1.0, 0.0) : vec2(0.0, 1.0));
    vec2 folded = ((reach > 1e-6) ? (outside_1 / vec2(max(reach, 1e-6))) : nearer);
    return (folded * mix(vec2(-1.0), vec2(1.0), greaterThanEqual(point_1, vec2(0.0))));
}

float erf7_(float value) {
    float x_1 = (value * 1.1283792);
    float xx = (x_1 * x_1);
    float series = (x_1 + ((0.24295 + ((0.03395 + (0.0104 * xx)) * xx)) * (x_1 * xx)));
    return (series / sqrt((1.0 + (series * series))));
}

float power_distance(vec2 point_2, float exponent, float exponent_inv) {
    float xp = pow(point_2.x, exponent);
    float yp = pow(point_2.y, exponent);
    return pow((xp + yp), exponent_inv);
}

float shadow_mesh_coverage(vec2 uv_7) {
    float x_2 = ((uv_7.x * 4.0) - 2.0);
    float a = abs(x_2);
    float b = (((0.278393 + ((0.230389 + ((0.078108 * a) * a)) * a)) * a) + 1.0);
    float erf = (sign(x_2) * (1.0 - (1.0 / (((b * b) * b) * b))));
    return ((1.0 + erf) * 0.5);
}

vec3 linear_to_srgb(vec3 c) {
    vec3 m = abs(c);
    vec3 low_2 = (m * 12.92);
    vec3 high_2 = ((1.055 * pow(m, vec3(0.41666666))) - vec3(0.055));
    return (sign(c) * mix(high_2, low_2, lessThanEqual(m, vec3(0.0031308))));
}

vec3 srgb_to_linear(vec3 c_1) {
    vec3 m_1 = abs(c_1);
    vec3 low_3 = (m_1 / vec3(12.92));
    vec3 high_3 = pow(((m_1 + vec3(0.055)) / vec3(1.055)), vec3(2.4));
    return (sign(c_1) * mix(high_3, low_3, lessThanEqual(m_1, vec3(0.04045))));
}

float sat(vec3 c_2) {
    return (max(c_2.x, max(c_2.y, c_2.z)) - min(c_2.x, min(c_2.y, c_2.z)));
}

vec3 set_sat(vec3 c_3, float s) {
    float low_4 = min(c_3.x, min(c_3.y, c_3.z));
    float high_4 = max(c_3.x, max(c_3.y, c_3.z));
    return (((c_3 - vec3(low_4)) * s) / vec3(max((high_4 - low_4), 1e-8)));
}

float lum(vec3 c_4) {
    return dot(c_4, vec3(0.3, 0.59, 0.11));
}

vec3 set_lum(vec3 c_5, float l) {
    vec3 out_1 = vec3(0.0);
    float _e2 = lum(c_5);
    vec3 shifted = (c_5 + vec3((l - _e2)));
    float low_5 = min(shifted.x, min(shifted.y, shifted.z));
    float high_5 = max(shifted.x, max(shifted.y, shifted.z));
    float _e16 = lum(shifted);
    out_1 = shifted;
    if ((low_5 < 0.0)) {
        vec3 _e20 = out_1;
        out_1 = (vec3(_e16) + (((_e20 - vec3(_e16)) * _e16) / vec3(max((_e16 - low_5), 1e-8))));
    }
    if ((high_5 > 1.0)) {
        vec3 _e33 = out_1;
        out_1 = (vec3(_e16) + (((_e33 - vec3(_e16)) * (1.0 - _e16)) / vec3(max((high_5 - _e16), 1e-8))));
    }
    vec3 _e46 = out_1;
    return _e46;
}

vec3 nonseparable_b(int mode, vec3 cb, vec3 cs) {
    switch(mode) {
        case 25: {
            float _e3 = sat(cb);
            vec3 _e4 = set_sat(cs, _e3);
            float _e5 = lum(cb);
            vec3 _e6 = set_lum(_e4, _e5);
            return _e6;
        }
        case 26: {
            float _e7 = sat(cs);
            vec3 _e8 = set_sat(cb, _e7);
            float _e9 = lum(cb);
            vec3 _e10 = set_lum(_e8, _e9);
            return _e10;
        }
        case 27: {
            float _e11 = lum(cb);
            vec3 _e12 = set_lum(cs, _e11);
            return _e12;
        }
        case 28: {
            float _e13 = lum(cs);
            vec3 _e14 = set_lum(cb, _e13);
            return _e14;
        }
        default: {
            return cs;
        }
    }
}

float hard_light(float cb_1, float cs_1) {
    if ((cs_1 <= 0.5)) {
        return (cb_1 * (2.0 * cs_1));
    }
    float d = ((2.0 * cs_1) - 1.0);
    return ((cb_1 + d) - (cb_1 * d));
}

float separable_b(int mode_1, float cb_2, float cs_2) {
    switch(mode_1) {
        case 14: {
            return (cb_2 * cs_2);
        }
        case 15: {
            return ((cb_2 + cs_2) - (cb_2 * cs_2));
        }
        case 16: {
            float _e7 = hard_light(cs_2, cb_2);
            return _e7;
        }
        case 17: {
            return min(cb_2, cs_2);
        }
        case 18: {
            return max(cb_2, cs_2);
        }
        case 19: {
            if ((cb_2 <= 0.0)) {
                return 0.0;
            }
            if ((cs_2 >= 1.0)) {
                return 1.0;
            }
            return min((cb_2 / (1.0 - cs_2)), 1.0);
        }
        case 20: {
            if ((cb_2 >= 1.0)) {
                return 1.0;
            }
            if ((cs_2 <= 0.0)) {
                return 0.0;
            }
            return (1.0 - min(((1.0 - cb_2) / cs_2), 1.0));
        }
        case 21: {
            float _e34 = hard_light(cb_2, cs_2);
            return _e34;
        }
        case 22: {
            float d_1 = ((cb_2 > 0.25) ? inversesqrt(max(cb_2, 1e-8)) : ((((16.0 * cb_2) - 12.0) * cb_2) + 4.0));
            float dd = ((cb_2 > 0.25) ? sqrt(max(cb_2, 0.0)) : (d_1 * cb_2));
            if ((cs_2 <= 0.5)) {
                return (cb_2 - (((1.0 - (2.0 * cs_2)) * cb_2) * (1.0 - cb_2)));
            }
            return (cb_2 + (((2.0 * cs_2) - 1.0) * (dd - cb_2)));
        }
        case 23: {
            return abs((cb_2 - cs_2));
        }
        case 24: {
            return ((cb_2 + cs_2) - ((2.0 * cb_2) * cs_2));
        }
        default: {
            return cs_2;
        }
    }
}

vec4 blend_tint(int mode_2, vec4 src, vec4 dst, float under_share) {
    float sa = 0.0;
    float da = 0.0;
    vec3 cs_3 = vec3(0.0);
    vec3 cb_3 = vec3(0.0);
    vec3 mixed = vec3(0.0);
    sa = src.w;
    da = dst.w;
    switch(mode_2) {
        case 0: {
            return vec4(0.0);
        }
        case 1: {
            return src;
        }
        case 2: {
            return dst;
        }
        case 3: {
            float _e10 = sa;
            return (src + (dst * (1.0 - _e10)));
        }
        case 4: {
            float _e15 = da;
            return (dst + (src * (1.0 - _e15)));
        }
        case 5: {
            float _e20 = da;
            return (src * _e20);
        }
        case 6: {
            float _e22 = sa;
            return (dst * _e22);
        }
        case 7: {
            float _e24 = da;
            return (src * (1.0 - _e24));
        }
        case 8: {
            float _e28 = sa;
            return (dst * (1.0 - _e28));
        }
        case 9: {
            float _e32 = da;
            float _e34 = sa;
            return ((src * _e32) + (dst * (1.0 - _e34)));
        }
        case 10: {
            float _e39 = sa;
            float _e41 = da;
            return ((dst * _e39) + (src * (1.0 - _e41)));
        }
        case 11: {
            float _e46 = da;
            float _e50 = sa;
            return ((src * (1.0 - _e46)) + (dst * (1.0 - _e50)));
        }
        case 12: {
            return min((src + dst), vec4(1.0));
        }
        case 13: {
            return (src * dst);
        }
        default: {
            break;
        }
    }
    float _e63 = sa;
    if ((_e63 > 0.0)) {
        float _e67 = sa;
        cs_3 = clamp((src.xyz / vec3(_e67)), vec3(0.0), vec3(1.0));
    }
    float _e78 = da;
    if ((_e78 > 0.0)) {
        float _e82 = da;
        cb_3 = clamp((dst.xyz / vec3(_e82)), vec3(0.0), vec3(1.0));
    }
    if ((mode_2 >= 25)) {
        vec3 _e93 = cb_3;
        vec3 _e94 = cs_3;
        vec3 _e95 = nonseparable_b(mode_2, _e93, _e94);
        mixed = _e95;
    } else {
        float _e97 = cb_3.x;
        float _e99 = cs_3.x;
        float _e100 = separable_b(mode_2, _e97, _e99);
        float _e102 = cb_3.y;
        float _e104 = cs_3.y;
        float _e105 = separable_b(mode_2, _e102, _e104);
        float _e107 = cb_3.z;
        float _e109 = cs_3.z;
        float _e110 = separable_b(mode_2, _e107, _e109);
        mixed = vec3(_e100, _e105, _e110);
    }
    float _e112 = sa;
    float _e113 = da;
    vec3 _e117 = cs_3;
    float _e119 = sa;
    float _e120 = da;
    vec3 _e122 = mixed;
    vec3 covered_1 = (((_e112 * (1.0 - _e113)) * _e117) + ((_e119 * _e120) * _e122));
    float _e125 = sa;
    float _e128 = da;
    float through = (((1.0 - _e125) * _e128) * under_share);
    vec3 _e131 = cb_3;
    float _e134 = sa;
    return vec4((covered_1 + (through * _e131)), (_e134 + through));
}

int mode_of(int given, int packed_modes) {
    if ((given > 31)) {
        return ((packed_modes >> 5u) & 31);
    }
    return given;
}

float ordered_dither(vec2 frag) {
    uint x_3 = (uint(frag.x) % 8u);
    uint y = (uint(frag.y) ^ x_3);
    uint m_2 = (((((((y & 1u) << 5u) | ((x_3 & 1u) << 4u)) | ((y & 2u) << 2u)) | ((x_3 & 2u) << 1u)) | ((y & 4u) >> 1u)) | ((x_3 & 4u) >> 2u));
    return ((float(m_2) * 0.015625) - 0.4921875);
}

bool has_more_than_two(int given_1) {
    return (given_1 != 2);
}

void main() {
    vec3 position = _p2vs_location0;
    vec2 uv = _p2vs_location1;
    vec4 tint = _p2vs_location2;
    VertexOutput out_ = VertexOutput(vec4(0.0), vec3(0.0), vec2(0.0), vec4(0.0), vec2(0.0));
    out_.position = vec4(position.xy, 0.0, position.z);
    out_.clip = position;
    out_.uv = uv;
    out_.tint = tint;
    vec2 _e13 = runtime_to_local(position);
    out_.local = _e13;
    VertexOutput _e14 = out_;
    gl_Position = _e14.position;
    _vs2fs_location0 = _e14.clip;
    _vs2fs_location1 = _e14.uv;
    _vs2fs_location2 = _e14.tint;
    _vs2fs_location3 = _e14.local;
    gl_Position.yz = vec2(-gl_Position.y, gl_Position.z * 2.0 - gl_Position.w);
    return;
}

