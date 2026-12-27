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

layout(std140) uniform Paint_block_0Fragment { Paint _group_1_binding_0_fs; };

uniform highp sampler2D _group_0_binding_0_fs;

uniform highp sampler2D _group_0_binding_2_fs;

smooth in vec3 _vs2fs_location0;
smooth in vec2 _vs2fs_location1;
smooth in vec4 _vs2fs_location2;
smooth in vec2 _vs2fs_location3;
layout(location = 0) out vec4 _fs2p_location0;

vec4 sample_stops(float t, int count) {
    vec4 result = vec4(0.0);
    int i = 1;
    vec4 _e5 = _group_1_binding_0_fs.stops[0];
    result = _e5;
    bool loop_init = true;
    while(true) {
        if (!loop_init) {
            int _e45 = i;
            i = (_e45 + 1);
        }
        loop_init = false;
        int _e9 = i;
        if ((_e9 < count)) {
        } else {
            break;
        }
        {
            int _e13 = i;
            float lower_1 = _group_1_binding_0_fs.offsets[(_e13 - 1)];
            int _e20 = i;
            float upper_1 = _group_1_binding_0_fs.offsets[_e20];
            float span = max((upper_1 - lower_1), 1e-6);
            float local = clamp(((t - lower_1) / span), 0.0, 1.0);
            if ((t >= lower_1)) {
                int _e34 = i;
                vec4 _e38 = _group_1_binding_0_fs.stops[(_e34 - 1)];
                int _e41 = i;
                vec4 _e43 = _group_1_binding_0_fs.stops[_e41];
                result = mix(_e38, _e43, local);
            }
        }
    }
    vec4 _e48 = result;
    return _e48;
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

vec4 gradient_color(float t_2, int count_1) {
    float at = 0.0;
    if ((count_1 <= 0)) {
        at = t_2;
        float _e7 = at;
        vec4 _e11 = textureLod(_group_0_binding_0_fs, vec2(vec2(_e7, 0.5)), 0.0);
        return _e11;
    }
    vec4 _e12 = sample_stops(t_2, count_1);
    return _e12;
}

vec3 rounded_rect_space(VertexOutput in_1) {
    vec2 uv_1 = vec2(0.0);
    uv_1 = in_1.uv;
    vec2 _e4 = uv_1;
    float _e10 = _group_1_binding_0_fs.geometry.x;
    return ((_e10 > 0.5) ? vec3(_e4, 1.0) : in_1.clip);
}

vec2 to_gradient_space(vec3 clip_1) {
    vec4 _e4 = _group_1_binding_0_fs.to_local[0];
    vec4 _e11 = _group_1_binding_0_fs.to_local[1];
    vec4 _e19 = _group_1_binding_0_fs.to_local[2];
    vec3 mapped = (((_e4.xyz * clip_1.x) + (_e11.xyz * clip_1.y)) + (_e19.xyz * clip_1.z));
    return (mapped.xy / vec2(max(mapped.z, 1e-6)));
}

vec2 gradient_space(VertexOutput in_2) {
    vec2 uv_2 = vec2(0.0);
    uv_2 = in_2.uv;
    vec2 _e4 = uv_2;
    float _e10 = _group_1_binding_0_fs.geometry.x;
    vec3 source = ((_e10 > 0.5) ? vec3(_e4, 1.0) : in_2.clip);
    vec2 _e14 = to_gradient_space(source);
    return _e14;
}

vec2 texture_size() {
    vec4 _e3 = _group_1_binding_0_fs.stops[3];
    return _e3.xy;
}

vec2 snapped(vec2 coord) {
    float _e4 = _group_1_binding_0_fs.params.z;
    float _e10 = _group_1_binding_0_fs.params.z;
    if (((_e4 < 0.5) || (_e10 > 1.5))) {
        return coord;
    }
    vec2 _e14 = texture_size();
    return ((floor((coord * _e14)) + vec2(0.5)) / _e14);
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

vec4 cubic(vec2 coord_1, vec2 low, vec2 high) {
    vec4 total = vec4(0.0);
    int j = -1;
    int i_1 = 0;
    vec2 _e3 = texture_size();
    vec2 position_2 = ((coord_1 * _e3) - vec2(0.5));
    vec2 base = floor(position_2);
    vec2 offset_1 = (position_2 - base);
    bool loop_init_1 = true;
    while(true) {
        if (!loop_init_1) {
            int _e55 = j;
            j = (_e55 + 1);
        }
        loop_init_1 = false;
        int _e15 = j;
        if ((_e15 <= 2)) {
        } else {
            break;
        }
        {
            int _e18 = j;
            float _e22 = cubic_weight((float(_e18) - offset_1.y));
            i_1 = -1;
            bool loop_init_2 = true;
            while(true) {
                if (!loop_init_2) {
                    int _e52 = i_1;
                    i_1 = (_e52 + 1);
                }
                loop_init_2 = false;
                int _e25 = i_1;
                if ((_e25 <= 2)) {
                } else {
                    break;
                }
                {
                    int _e28 = i_1;
                    float _e32 = cubic_weight((float(_e28) - offset_1.x));
                    float weight_1 = (_e32 * _e22);
                    int _e34 = i_1;
                    int _e36 = j;
                    vec2 texel_2 = clamp((((base + vec2(float(_e34), float(_e36))) + vec2(0.5)) / _e3), low, high);
                    vec4 _e45 = total;
                    vec4 _e49 = textureLod(_group_0_binding_0_fs, vec2(texel_2), 0.0);
                    total = (_e45 + (_e49 * weight_1));
                }
            }
        }
    }
    float _e59 = total.w;
    float alpha_3 = clamp(_e59, 0.0, 1.0);
    vec4 _e63 = total;
    return vec4(clamp(_e63.xyz, vec3(0.0), vec3(alpha_3)), alpha_3);
}

float level_of(vec2 texels) {
    vec2 _e1 = dFdx(texels);
    vec2 _e3 = dFdy(texels);
    float per_pixel_1 = max(length(_e1), length(_e3));
    return max(log2(max(per_pixel_1, 1e-6)), 0.0);
}

vec4 sampled(vec2 coord_2, vec2 texels_1, vec2 low_1, vec2 high_1) {
    float _e7 = _group_1_binding_0_fs.params.z;
    if ((_e7 > 3.5)) {
        vec2 _e10 = dFdx(texels_1);
        vec2 _e12 = dFdy(texels_1);
        vec2 per_pixel_2 = (abs(_e10) + abs(_e12));
        vec2 apart = clamp(((per_pixel_2 - vec2(1.0)) * 0.5), vec2(0.0), vec2(0.5));
        vec2 _e31 = texture_size();
        vec2 half_ = (mix(vec2(0.0), apart, greaterThan(per_pixel_2, vec2(1.0625))) / _e31);
        vec2 a = clamp((coord_2 - half_), low_1, high_1);
        vec2 b = clamp((coord_2 + half_), low_1, high_1);
        vec4 _e40 = textureLod(_group_0_binding_0_fs, vec2(a), 0.0);
        vec4 _e47 = textureLod(_group_0_binding_0_fs, vec2(vec2(b.x, a.y)), 0.0);
        vec4 _e55 = textureLod(_group_0_binding_0_fs, vec2(vec2(a.x, b.y)), 0.0);
        vec4 _e60 = textureLod(_group_0_binding_0_fs, vec2(b), 0.0);
        return (0.25 * (((_e40 + _e47) + _e55) + _e60));
    }
    float _e67 = _group_1_binding_0_fs.params.z;
    if ((_e67 > 2.5)) {
        float _e72 = level_of(texels_1);
        vec4 _e73 = textureLod(_group_0_binding_0_fs, vec2(coord_2), _e72);
        return _e73;
    }
    float _e77 = _group_1_binding_0_fs.params.z;
    if ((_e77 > 1.5)) {
        vec4 _e80 = cubic(coord_2, low_1, high_1);
        return _e80;
    }
    vec2 _e83 = snapped(coord_2);
    vec4 _e85 = textureLod(_group_0_binding_0_fs, vec2(_e83), 0.0);
    return _e85;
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

vec4 sample_mesh(vec2 uv_5) {
    vec4 texel = vec4(0.0);
    vec4 _e3 = _group_1_binding_0_fs.geometry;
    vec2 tile_4 = _e3.yz;
    vec2 _e5 = tile_uv(uv_5, tile_4);
    vec2 _e6 = texture_size();
    vec4 _e12 = sampled(_e5, (uv_5 * _e6), vec2(0.0), vec2(1.0));
    texel = _e12;
    bool _e14 = decaled(uv_5, tile_4);
    if (_e14) {
        texel = vec4(0.0);
    }
    vec4 tint_2 = _group_1_binding_0_fs.stops[0];
    vec4 premultiplied_1 = vec4((tint_2.xyz * tint_2.w), tint_2.w);
    vec4 _e26 = texel;
    float _e31 = _group_1_binding_0_fs.geometry.x;
    return ((_e26 * premultiplied_1) * _e31);
}

vec4 sample_image(vec3 clip_2) {
    vec2 coord_3 = vec2(0.0);
    vec4 texel_1 = vec4(0.0);
    vec2 _e1 = to_gradient_space(clip_2);
    vec4 _e4 = _group_1_binding_0_fs.geometry;
    vec2 tile_5 = _e4.wy;
    vec2 _e6 = tile_uv(_e1, tile_5);
    coord_3 = _e6;
    vec4 source_1 = _group_1_binding_0_fs.stops[0];
    vec2 _e13 = coord_3;
    coord_3 = (source_1.xy + (_e13 * (source_1.zw - source_1.xy)));
    vec2 _e19 = texture_size();
    vec2 half_texel = (vec2(0.5) / _e19);
    vec2 low_2 = min((source_1.xy + half_texel), (source_1.zw - half_texel));
    vec2 high_2 = max((source_1.xy + half_texel), (source_1.zw - half_texel));
    vec2 _e33 = coord_3;
    coord_3 = clamp(_e33, low_2, high_2);
    vec2 _e35 = texture_size();
    vec2 texels_2 = ((source_1.xy + (_e1 * (source_1.zw - source_1.xy))) * _e35);
    vec2 _e43 = coord_3;
    vec4 _e44 = sampled(_e43, texels_2, low_2, high_2);
    texel_1 = _e44;
    bool _e46 = decaled(_e1, tile_5);
    if (_e46) {
        texel_1 = vec4(0.0);
    }
    vec4 tint_3 = _group_1_binding_0_fs.stops[1];
    vec4 premultiplied_2 = vec4((tint_3.xyz * tint_3.w), tint_3.w);
    vec4 _e58 = texel_1;
    float _e63 = _group_1_binding_0_fs.geometry.z;
    return ((_e58 * premultiplied_2) * _e63);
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

vec4 uncovered() {
    vec4 tint_4 = _group_1_binding_0_fs.stops[0];
    return vec4((tint_4.xyz * tint_4.w), tint_4.w);
}

float rrect_blur_coverage(vec3 clip_3) {
    vec2 _e1 = to_gradient_space(clip_3);
    vec4 _e4 = _group_1_binding_0_fs.geometry;
    vec2 adjust = _e4.xy;
    float s_inv = _group_1_binding_0_fs.geometry.z;
    float min_edge = _group_1_binding_0_fs.geometry.w;
    float scale = _group_1_binding_0_fs.offsets.x;
    float r1_ = _group_1_binding_0_fs.params.z;
    float exponent_1 = _group_1_binding_0_fs.params.w;
    vec2 centered = abs(_e1);
    vec2 adjusted = (centered - adjust);
    float _e33 = power_distance(max(adjusted, vec2(0.0)), exponent_1, (1.0 / exponent_1));
    float inside_2 = min(max(adjusted.x, adjusted.y), 0.0);
    float distance_1 = ((_e33 + inside_2) - r1_);
    float _e43 = erf7_((s_inv * (min_edge + distance_1)));
    float _e45 = erf7_((s_inv * distance_1));
    float coverage_1 = (scale * (_e43 - _e45));
    return clamp(coverage_1, 0.0, 1.0);
}

float rounded_rect_coverage(vec3 clip_4) {
    float coverage = 0.0;
    vec2 _e1 = to_gradient_space(clip_4);
    vec4 _e4 = _group_1_binding_0_fs.geometry;
    vec2 half_size_2 = _e4.zw;
    float _e9 = _group_1_binding_0_fs.params.z;
    float radius_2 = clamp(_e9, 0.0, min(half_size_2.x, half_size_2.y));
    float _e18 = _group_1_binding_0_fs.params.w;
    float stroke_1 = max(_e18, 0.0);
    float half_1 = (stroke_1 * 0.5);
    float _e26 = _group_1_binding_0_fs.geometry.y;
    float grown = ((stroke_1 > 0.0) ? _e26 : radius_2);
    float _e32 = rounded_rect_distance(_e1, (half_size_2 + vec2(half_1)), grown);
    vec2 _e35 = rounded_rect_normal(_e1, (half_size_2 + vec2(half_1)), grown);
    vec2 _e36 = dFdx(_e1);
    vec2 _e38 = dFdy(_e1);
    vec2 gradient = vec2(dot(_e35, _e36), dot(_e35, _e38));
    float per_pixel_3 = max(length(gradient), 1e-6);
    coverage = clamp((0.5 - (_e32 / per_pixel_3)), 0.0, 1.0);
    vec2 shrunk = (half_size_2 - vec2(half_1));
    if (((stroke_1 > 0.0) && (min(shrunk.x, shrunk.y) > 0.0))) {
        float _e64 = rounded_rect_distance(_e1, shrunk, max((radius_2 - half_1), 0.0));
        float _e71 = coverage;
        coverage = (_e71 - clamp((0.5 - (_e64 / per_pixel_3)), 0.0, 1.0));
    }
    float _e73 = coverage;
    return _e73;
}

float disc_coverage(vec2 point_3, vec2 axes) {
    float stroke = 0.0;
    float implicit = (length((point_3 / axes)) - 1.0);
    vec2 scaled = (point_3 / axes);
    vec2 along = (scaled / (axes * max(length(scaled), 1e-6)));
    vec2 _e12 = dFdx(point_3);
    vec2 _e14 = dFdy(point_3);
    vec2 gradient_1 = vec2(dot(along, _e12), dot(along, _e14));
    float per_pixel_4 = max(length(gradient_1), 1e-6);
    float _e23 = _group_1_binding_0_fs.params.w;
    stroke = _e23;
    float _e25 = stroke;
    if ((_e25 > 0.0)) {
        float k1_ = max(length((point_3 / axes)), 1e-6);
        float k2_ = length((point_3 / (axes * axes)));
        float _e35 = stroke;
        stroke = ((_e35 * k2_) / k1_);
    }
    float _e38 = stroke;
    float _e39 = coverage_of(implicit, per_pixel_4, _e38);
    return _e39;
}

float ellipse_coverage(vec3 clip_5) {
    vec2 _e1 = to_gradient_space(clip_5);
    vec4 _e4 = _group_1_binding_0_fs.geometry;
    float _e9 = disc_coverage(_e1, max(_e4.zw, vec2(1e-6)));
    return _e9;
}

float point_field_coverage(vec2 uv_6) {
    float _e4 = disc_coverage(uv_6, vec2(1.0, 1.0));
    return _e4;
}

float shadow_mesh_coverage(vec2 uv_7) {
    float x_2 = ((uv_7.x * 4.0) - 2.0);
    float a_1 = abs(x_2);
    float b_1 = (((0.278393 + ((0.230389 + ((0.078108 * a_1) * a_1)) * a_1)) * a_1) + 1.0);
    float erf = (sign(x_2) * (1.0 - (1.0 / (((b_1 * b_1) * b_1) * b_1))));
    return ((1.0 + erf) * 0.5);
}

vec4 blur_along_axis(vec3 clip_6) {
    float ratio = 0.0;
    float weight = 1.0;
    vec4 total_1 = vec4(0.0);
    float weight_sum = 1.0;
    float i_2 = 1.0;
    float offset = 0.0;
    float both = 0.0;
    vec2 _e1 = to_gradient_space(clip_6);
    vec4 _e4 = _group_1_binding_0_fs.geometry;
    vec2 step_ = _e4.zw;
    float _e9 = _group_1_binding_0_fs.params.z;
    float sigma = max(_e9, 0.0001);
    float reach_1 = max(((sigma - 0.5) * 1.7320508), 0.0);
    float spread = max((reach_1 / 32.0), 1.0);
    float taps = min(ceil((reach_1 / spread)), 32.0);
    float last = exp((((-0.5 * spread) * spread) / (sigma * sigma)));
    float fall = (last * last);
    ratio = last;
    vec4 _e43 = textureLod(_group_0_binding_0_fs, vec2(clamp(_e1, vec2(0.0), vec2(1.0))), 0.0);
    total_1 = _e43;
    float _e52 = _group_1_binding_0_fs.params.w;
    bool paired = ((spread == 1.0) && (_e52 > 0.5));
    while(true) {
        float _e58 = i_2;
        if ((_e58 > taps)) {
            break;
        }
        float _e60 = weight;
        float _e61 = ratio;
        weight = (_e60 * _e61);
        float _e63 = ratio;
        ratio = (_e63 * fall);
        float _e65 = i_2;
        offset = (_e65 * spread);
        float _e68 = weight;
        both = _e68;
        float _e70 = i_2;
        i_2 = (_e70 + 1.0);
        float _e73 = i_2;
        if ((paired && (_e73 <= taps))) {
            float _e76 = weight;
            float _e77 = ratio;
            weight = (_e76 * _e77);
            float _e79 = ratio;
            ratio = (_e79 * fall);
            float _e81 = both;
            float _e82 = weight;
            both = (_e81 + _e82);
            float _e84 = offset;
            float _e85 = weight;
            float _e86 = both;
            offset = (_e84 + (_e85 / _e86));
            float _e89 = i_2;
            i_2 = (_e89 + 1.0);
        }
        float _e92 = offset;
        vec2 ahead = clamp((_e1 + (step_ * _e92)), vec2(0.0), vec2(1.0));
        float _e100 = offset;
        vec2 behind = clamp((_e1 - (step_ * _e100)), vec2(0.0), vec2(1.0));
        vec4 _e108 = total_1;
        vec4 _e112 = textureLod(_group_0_binding_0_fs, vec2(ahead), 0.0);
        vec4 _e116 = textureLod(_group_0_binding_0_fs, vec2(behind), 0.0);
        float _e118 = both;
        total_1 = (_e108 + ((_e112 + _e116) * _e118));
        float _e121 = weight_sum;
        float _e122 = both;
        weight_sum = (_e121 + (2.0 * _e122));
    }
    vec4 _e126 = total_1;
    float _e127 = weight_sum;
    return (_e126 / vec4(max(_e127, 1e-6)));
}

vec4 sample_or_nothing(vec2 uv_8) {
    if ((any(lessThan(uv_8, vec2(0.0))) || any(greaterThan(uv_8, vec2(1.0))))) {
        return vec4(0.0);
    }
    vec4 _e15 = textureLod(_group_0_binding_0_fs, vec2(uv_8), 0.0);
    return _e15;
}

vec4 morphology_along_axis(vec3 clip_7) {
    vec4 best = vec4(0.0);
    float i_3 = 1.0;
    vec2 _e1 = to_gradient_space(clip_7);
    vec4 _e4 = _group_1_binding_0_fs.geometry;
    vec2 step_1 = _e4.zw;
    float taps_1 = _group_1_binding_0_fs.params.z;
    float _e13 = _group_1_binding_0_fs.params.w;
    bool dilate = (_e13 > 0.5);
    vec4 _e16 = sample_or_nothing(_e1);
    best = _e16;
    while(true) {
        float _e20 = i_3;
        if ((_e20 > taps_1)) {
            break;
        }
        float _e22 = i_3;
        vec4 _e25 = sample_or_nothing((_e1 + (step_1 * _e22)));
        float _e26 = i_3;
        vec4 _e29 = sample_or_nothing((_e1 - (step_1 * _e26)));
        if (dilate) {
            vec4 _e30 = best;
            best = max(_e30, max(_e25, _e29));
        } else {
            vec4 _e33 = best;
            best = min(_e33, min(_e25, _e29));
        }
        float _e36 = i_3;
        i_3 = (_e36 + 1.0);
    }
    vec4 _e39 = best;
    return _e39;
}

vec3 linear_to_srgb(vec3 c) {
    vec3 m = abs(c);
    vec3 low_3 = (m * 12.92);
    vec3 high_3 = ((1.055 * pow(m, vec3(0.41666666))) - vec3(0.055));
    return (sign(c) * mix(high_3, low_3, lessThanEqual(m, vec3(0.0031308))));
}

vec3 srgb_to_linear(vec3 c_1) {
    vec3 m_1 = abs(c_1);
    vec3 low_4 = (m_1 / vec3(12.92));
    vec3 high_4 = pow(((m_1 + vec3(0.055)) / vec3(1.055)), vec3(2.4));
    return (sign(c_1) * mix(high_4, low_4, lessThanEqual(m_1, vec3(0.04045))));
}

float sat(vec3 c_2) {
    return (max(c_2.x, max(c_2.y, c_2.z)) - min(c_2.x, min(c_2.y, c_2.z)));
}

vec3 set_sat(vec3 c_3, float s) {
    float low_5 = min(c_3.x, min(c_3.y, c_3.z));
    float high_5 = max(c_3.x, max(c_3.y, c_3.z));
    if ((high_5 <= low_5)) {
        return vec3(0.0);
    }
    return (((c_3 - vec3(low_5)) * s) / vec3((high_5 - low_5)));
}

float lum(vec3 c_4) {
    return dot(c_4, vec3(0.3, 0.59, 0.11));
}

vec3 set_lum(vec3 c_5, float l) {
    vec3 out_1 = vec3(0.0);
    float _e2 = lum(c_5);
    vec3 shifted = (c_5 + vec3((l - _e2)));
    float low_6 = min(shifted.x, min(shifted.y, shifted.z));
    float high_6 = max(shifted.x, max(shifted.y, shifted.z));
    float _e16 = lum(shifted);
    out_1 = shifted;
    if ((low_6 < 0.0)) {
        vec3 _e20 = out_1;
        out_1 = (vec3(_e16) + (((_e20 - vec3(_e16)) * _e16) / vec3(max((_e16 - low_6), 1e-8))));
    }
    if ((high_6 > 1.0)) {
        vec3 _e33 = out_1;
        out_1 = (vec3(_e16) + (((_e33 - vec3(_e16)) * (1.0 - _e16)) / vec3(max((high_6 - _e16), 1e-8))));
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

vec4 filtered(vec4 premultiplied) {
    vec4 color = vec4(0.0);
    vec4 out_2 = vec4(0.0);
    float kind = _group_1_binding_0_fs.filter_params.x;
    if ((kind < 0.5)) {
        return premultiplied;
    }
    if ((kind > 4.5)) {
        float _e13 = _group_1_binding_0_fs.recolor[0].x;
        vec4 _e19 = _group_1_binding_0_fs.filter_offset;
        vec4 _e21 = blend_tint(int((_e13 + 0.5)), _e19, premultiplied, 1.0);
        return _e21;
    }
    bool straight = (kind > 1.5);
    color = premultiplied;
    if (straight) {
        float _e26 = color.w;
        float alpha_4 = max(_e26, 1e-6);
        vec4 _e29 = color;
        float _e34 = color.w;
        color = vec4((_e29.xyz / vec3(alpha_4)), _e34);
    }
    if ((kind > 2.5)) {
        if ((kind < 3.5)) {
            vec4 _e41 = color;
            vec3 _e43 = linear_to_srgb(_e41.xyz);
            float _e45 = color.w;
            out_2 = vec4(_e43, _e45);
        } else {
            vec4 _e47 = color;
            vec3 _e49 = srgb_to_linear(_e47.xyz);
            float _e51 = color.w;
            out_2 = vec4(_e49, _e51);
        }
    } else {
        vec4 _e56 = _group_1_binding_0_fs.recolor[0];
        float _e58 = color.x;
        vec4 _e63 = _group_1_binding_0_fs.recolor[1];
        float _e65 = color.y;
        vec4 _e71 = _group_1_binding_0_fs.recolor[2];
        float _e73 = color.z;
        vec4 _e79 = _group_1_binding_0_fs.recolor[3];
        float _e81 = color.w;
        vec4 _e86 = _group_1_binding_0_fs.filter_offset;
        out_2 = (((((_e56 * _e58) + (_e63 * _e65)) + (_e71 * _e73)) + (_e79 * _e81)) + _e86);
    }
    if (straight) {
        float _e89 = out_2.w;
        float a_2 = clamp(_e89, 0.0, 1.0);
        vec4 _e93 = out_2;
        return vec4((_e93.xyz * a_2), a_2);
    }
    float _e98 = out_2.w;
    float alpha_5 = clamp(_e98, 0.0, 1.0);
    vec4 _e102 = out_2;
    return vec4(((alpha_5 <= 0.0) ? vec3(0.0) : _e102.xyz), alpha_5);
}

float ordered_dither(vec2 frag) {
    uint x_3 = (uint(frag.x) % 8u);
    uint y = (uint(frag.y) ^ x_3);
    uint m_2 = (((((((y & 1u) << 5u) | ((x_3 & 1u) << 4u)) | ((y & 2u) << 2u)) | ((x_3 & 2u) << 1u)) | ((y & 4u) >> 1u)) | ((x_3 & 4u) >> 2u));
    return ((float(m_2) * 0.015625) - 0.4921875);
}

vec4 dithered(vec4 color_1, vec2 frag_1) {
    float alpha = 0.0;
    float amplitude = _group_1_binding_0_fs.filter_params.z;
    if ((amplitude <= 0.0)) {
        return color_1;
    }
    float _e8 = ordered_dither(frag_1);
    float offset_2 = (_e8 * amplitude);
    alpha = color_1.w;
    float _e15 = alpha;
    return vec4((color_1.xyz + vec3(offset_2)), _e15);
}

vec4 dithered_gradient(vec4 color_2, vec2 frag_2) {
    float alpha_1 = 0.0;
    uint x_4 = uint(frag_2.x);
    uint both_1 = ((x_4 & 7u) | (((uint(frag_2.y) ^ x_4) & 7u) << 8u));
    uint spread_1 = ((((both_1 & 257u) << 4u) | ((both_1 & 514u) << 1u)) | ((both_1 >> 2u) & 257u));
    uint m_3 = ((spread_1 & 255u) | (spread_1 >> 7u));
    float _e41 = _group_1_binding_0_fs.filter_params.z;
    float offset_3 = (((float(m_3) * 0.015625) - 0.4921875) * _e41);
    alpha_1 = color_2.w;
    float _e48 = alpha_1;
    return vec4((color_2.xyz + vec3(offset_3)), _e48);
}

vec4 dithered_placed(vec4 color_3, vec2 frag_3) {
    float alpha_2 = 0.0;
    vec4 _e4 = _group_1_binding_0_fs.geometry;
    uvec2 start = floatBitsToUint(_e4.xy);
    uint x_5 = (uint(frag_3.x) + start.x);
    uint both_2 = ((x_5 & 7u) | ((((uint(frag_3.y) + start.y) ^ x_5) & 7u) << 8u));
    uint spread_2 = ((((both_2 & 257u) << 4u) | ((both_2 & 514u) << 1u)) | ((both_2 >> 2u) & 257u));
    uint m_4 = ((spread_2 & 255u) | (spread_2 >> 7u));
    float _e50 = _group_1_binding_0_fs.filter_params.z;
    float offset_4 = (((float(m_4) * 0.015625) - 0.4921875) * _e50);
    alpha_2 = color_3.w;
    float _e57 = alpha_2;
    return vec4((color_3.xyz + vec3(offset_4)), _e57);
}

vec4 plain_image(vec3 clip_8) {
    vec2 coord_4 = vec2(0.0);
    vec2 _e1 = to_gradient_space(clip_8);
    vec4 source_2 = _group_1_binding_0_fs.stops[0];
    vec4 bounds = _group_1_binding_0_fs.offsets;
    coord_4 = clamp((source_2.xy + (_e1 * (source_2.zw - source_2.xy))), bounds.xy, bounds.zw);
    float _e22 = _group_1_binding_0_fs.params.z;
    if ((_e22 > 0.5)) {
        vec2 _e25 = texture_size();
        vec2 _e26 = coord_4;
        coord_4 = ((floor((_e26 * _e25)) + vec2(0.5)) / _e25);
    }
    vec2 _e35 = coord_4;
    vec4 texel_3 = textureLod(_group_0_binding_0_fs, vec2(_e35), 0.0);
    vec4 tint_5 = _group_1_binding_0_fs.stops[1];
    float _e51 = _group_1_binding_0_fs.geometry.z;
    return ((texel_3 * vec4((tint_5.xyz * tint_5.w), tint_5.w)) * _e51);
}

vec4 simple_gradient(vec3 clip_9) {
    vec4 lower = vec4(0.0);
    vec4 upper = vec4(0.0);
    vec2 ends = vec2(0.0);
    vec2 _e1 = to_gradient_space(clip_9);
    vec4 _e4 = _group_1_binding_0_fs.geometry;
    vec2 axis = _e4.zw;
    float along_1 = (dot(_e1, axis) / max(dot(axis, axis), 1e-6));
    float _e15 = _group_1_binding_0_fs.params.y;
    float t_6 = clamp(((_e15 < 1.5) ? along_1 : length(_e1)), 0.0, 1.0);
    vec4 first_stop = _group_1_binding_0_fs.stops[0];
    vec4 second_stop = _group_1_binding_0_fs.stops[1];
    vec4 third_stop = _group_1_binding_0_fs.stops[2];
    vec4 fourth_stop = _group_1_binding_0_fs.stops[3];
    vec4 offsets = _group_1_binding_0_fs.offsets;
    lower = first_stop;
    upper = second_stop;
    ends = offsets.xy;
    float _e48 = _group_1_binding_0_fs.params.x;
    if (((_e48 > 2.5) && (t_6 >= offsets.y))) {
        lower = second_stop;
        upper = third_stop;
        ends = offsets.yz;
    }
    float _e58 = _group_1_binding_0_fs.params.x;
    if (((_e58 > 3.5) && (t_6 >= offsets.z))) {
        lower = third_stop;
        upper = fourth_stop;
        ends = offsets.zw;
    }
    float _e66 = ends.x;
    float _e69 = ends.y;
    float _e71 = ends.x;
    float local_1 = clamp(((t_6 - _e66) / max((_e69 - _e71), 1e-6)), 0.0, 1.0);
    vec4 _e79 = lower;
    vec4 _e80 = upper;
    vec4 color_5 = mix(_e79, _e80, local_1);
    return vec4((color_5.xyz * color_5.w), color_5.w);
}

vec4 shade(VertexOutput in_3, inout float covers_1) {
    vec4 color_4 = vec4(0.0);
    float t_4 = 0.0;
    bool covered = false;
    vec3 clip_10 = vec3(0.0);
    vec2 uv_9 = vec2(0.0);
    vec4 _e5 = _group_1_binding_0_fs.stops[0];
    color_4 = _e5;
    float kind_1 = _group_1_binding_0_fs.params.y;
    if ((kind_1 < 0.5)) {
        vec4 _e13 = color_4;
        float _e16 = color_4.w;
        float _e19 = color_4.w;
        return vec4((_e13.xyz * _e16), _e19);
    }
    float _e24 = _group_1_binding_0_fs.params.x;
    int count_2 = int(_e24);
    if (((kind_1 > 0.5) && (kind_1 < 1.5))) {
        vec4 _e33 = _group_1_binding_0_fs.geometry;
        vec2 axis_1 = _e33.zw;
        float length_squared = max(dot(axis_1, axis_1), 1e-6);
        vec2 _e38 = gradient_space(in_3);
        float t_7 = (dot(_e38, axis_1) / length_squared);
        float _e44 = _group_1_binding_0_fs.params.z;
        vec2 _e45 = tile_gradient(t_7, _e44);
        vec4 _e47 = gradient_color(_e45.x, count_2);
        color_4 = (_e47 * _e45.y);
    } else {
        if (((kind_1 > 1.5) && (kind_1 < 2.5))) {
            vec2 _e55 = gradient_space(in_3);
            float _e60 = _group_1_binding_0_fs.params.z;
            vec2 _e61 = tile_gradient(length(_e55), _e60);
            vec4 _e63 = gradient_color(_e61.x, count_2);
            color_4 = (_e63 * _e61.y);
        } else {
            if (((kind_1 > 2.5) && (kind_1 < 3.5))) {
                vec2 _e71 = gradient_space(in_3);
                float start_angle = _group_1_binding_0_fs.geometry.z;
                float _e79 = _group_1_binding_0_fs.geometry.w;
                float sweep = max((_e79 - start_angle), 1e-6);
                float angle = (atan(-(_e71.y), -(_e71.x)) + 3.1415927);
                float _e97 = _group_1_binding_0_fs.params.z;
                vec2 _e98 = tile_gradient(((angle - start_angle) / sweep), _e97);
                vec4 _e100 = gradient_color(_e98.x, count_2);
                color_4 = (_e100 * _e98.y);
            } else {
                if (((kind_1 > 8.5) && (kind_1 < 9.5))) {
                    vec2 _e108 = gradient_space(in_3);
                    float separation = _group_1_binding_0_fs.params.w;
                    float r0_ = _group_1_binding_0_fs.geometry.z;
                    float dr = _group_1_binding_0_fs.geometry.w;
                    float a_3 = ((separation * separation) - (dr * dr));
                    float b_2 = ((_e108.x * separation) + (r0_ * dr));
                    float c_6 = (dot(_e108, _e108) - (r0_ * r0_));
                    float magnitude = max((separation * separation), (dr * dr));
                    if ((abs(a_3) > (magnitude * 1e-5))) {
                        float disc = ((b_2 * b_2) - (a_3 * c_6));
                        if ((disc >= 0.0)) {
                            float root = sqrt(disc);
                            float far = max(((b_2 + root) / a_3), ((b_2 - root) / a_3));
                            float near = min(((b_2 + root) / a_3), ((b_2 - root) / a_3));
                            if (((r0_ + (far * dr)) >= 0.0)) {
                                t_4 = far;
                                covered = true;
                            } else {
                                if (((r0_ + (near * dr)) >= 0.0)) {
                                    t_4 = near;
                                    covered = true;
                                }
                            }
                        }
                    } else {
                        if ((abs(b_2) > 1e-6)) {
                            float only = (c_6 / (2.0 * b_2));
                            if (((r0_ + (only * dr)) >= 0.0)) {
                                t_4 = only;
                                covered = true;
                            }
                        }
                    }
                    float _e179 = t_4;
                    float _e183 = _group_1_binding_0_fs.params.z;
                    vec2 _e184 = tile_gradient(_e179, _e183);
                    vec4 _e186 = gradient_color(_e184.x, count_2);
                    bool _e191 = covered;
                    color_4 = ((_e186 * _e184.y) * (_e191 ? 1.0 : 0.0));
                }
            }
        }
    }
    clip_10 = in_3.clip;
    uv_9 = in_3.uv;
    switch(int((kind_1 + 0.5))) {
        case 4: {
            if (IMAGES) {
                vec3 _e202 = clip_10;
                vec4 _e203 = sample_image(_e202);
                return _e203;
            }
            break;
        }
        case 7: {
            if (SHAPES) {
                vec3 _e205 = rounded_rect_space(in_3);
                float _e206 = rounded_rect_coverage(_e205);
                covers_1 = _e206;
                vec4 _e207 = uncovered();
                return _e207;
            }
            break;
        }
        case 8: {
            if (SHAPES) {
                vec3 _e209 = clip_10;
                float _e210 = ellipse_coverage(_e209);
                covers_1 = _e210;
                vec4 _e211 = uncovered();
                return _e211;
            }
            break;
        }
        case 12: {
            if (SHAPES) {
                vec3 _e213 = clip_10;
                float _e214 = rrect_blur_coverage(_e213);
                covers_1 = _e214;
                vec4 _e215 = uncovered();
                return _e215;
            }
            break;
        }
        case 13: {
            if (SHAPES) {
                vec2 _e217 = uv_9;
                float _e218 = point_field_coverage(_e217);
                covers_1 = _e218;
                vec4 _e219 = uncovered();
                return _e219;
            }
            break;
        }
        case 14: {
            if (SHAPES) {
                vec2 _e221 = uv_9;
                float _e222 = shadow_mesh_coverage(_e221);
                covers_1 = _e222;
                vec4 _e223 = uncovered();
                return _e223;
            }
            break;
        }
        case 6: {
            if (PASSES) {
                vec3 _e225 = clip_10;
                vec4 _e226 = blur_along_axis(_e225);
                return _e226;
            }
            break;
        }
        case 11: {
            if (PASSES) {
                vec3 _e228 = clip_10;
                vec4 _e229 = morphology_along_axis(_e228);
                return _e229;
            }
            break;
        }
        case 10: {
            if (MESHES) {
                vec2 _e231 = uv_9;
                vec4 _e232 = sample_mesh(_e231);
                return _e232;
            }
            break;
        }
        default: {
            break;
        }
    }
    if (((kind_1 > 4.5) && (kind_1 < 5.5))) {
        vec4 _e242 = textureLod(_group_0_binding_0_fs, vec2(in_3.uv), 0.0);
        float coverage_2 = _e242.x;
        covers_1 = coverage_2;
        vec4 _e244 = uncovered();
        return _e244;
    }
    vec4 _e245 = color_4;
    float _e248 = color_4.w;
    float _e251 = color_4.w;
    return vec4((_e245.xyz * _e248), _e251);
}

void main() {
    VertexOutput in_ = VertexOutput(gl_FragCoord, _vs2fs_location0, _vs2fs_location1, _vs2fs_location2, _vs2fs_location3);
    float covers = 1.0;
    vec4 shaded = vec4(0.0);
    vec3 plain_clip = vec3(0.0);
    vec3 image_clip = vec3(0.0);
    vec3 gradient_clip = vec3(0.0);
    int tint_mode = 0;
    vec4 tinted = vec4(0.0);
    vec4 tint_1 = vec4(0.0);
    vec4 under = vec4(0.0);
    vec2 place = vec2(0.0);
    vec4 position_1 = vec4(0.0);
    if (ONE_COLOR) {
        vec4 color_6 = _group_1_binding_0_fs.stops[0];
        shaded = vec4((color_6.xyz * color_6.w), color_6.w);
    } else {
        if (PLAIN_IMAGES) {
            plain_clip = in_.clip;
            vec3 _e17 = plain_clip;
            vec4 _e18 = plain_image(_e17);
            shaded = _e18;
        } else {
            if (false) {
                image_clip = in_.clip;
                vec3 _e39 = image_clip;
                vec4 _e40 = sample_image(_e39);
                shaded = _e40;
            } else {
                if (false) {
                    gradient_clip = in_.clip;
                    vec3 _e61 = gradient_clip;
                    vec4 _e62 = simple_gradient(_e61);
                    shaded = _e62;
                } else {
                    vec4 _e63 = shade(in_, covers);
                    shaded = _e63;
                }
            }
        }
    }
    float _e67 = _group_1_binding_0_fs.filter_params.y;
    int packed_modes = int((_e67 + 0.5));
    tint_mode = packed_modes;
    if (DST_READ) {
        tint_mode = (packed_modes & 31);
    }
    vec4 _e76 = shaded;
    tinted = (in_.tint * _e76);
    if (TINT_BLENDS) {
        int _e80 = tint_mode;
        if ((_e80 != 13)) {
            tint_1 = in_.tint;
            int _e85 = tint_mode;
            vec4 _e86 = shaded;
            vec4 _e87 = tint_1;
            vec4 _e89 = blend_tint(_e85, _e86, _e87, 1.0);
            tinted = _e89;
        }
    }
    vec4 _e90 = tinted;
    float _e94 = _group_1_binding_0_fs.filter_params.w;
    tinted = (_e90 * _e94);
    if (FILTERS) {
        vec4 _e97 = tinted;
        vec4 _e98 = filtered(_e97);
        tinted = _e98;
    }
    vec4 _e99 = tinted;
    float _e100 = covers;
    tinted = (_e99 * _e100);
    if (DST_READ) {
        float _e107 = _group_1_binding_0_fs.to_local[0].w;
        float _e112 = _group_1_binding_0_fs.to_local[1].w;
        vec2 corner = vec2(_e107, _e112);
        if (DST_SAMPLED) {
            vec2 ndc = (in_.clip.xy / vec2(in_.clip.z));
            place = vec2((0.5 + (0.5 * ndc.x)), (0.5 - (0.5 * ndc.y)));
            float packed_size = _group_1_binding_0_fs.to_local[2].w;
            if ((packed_size > 0.0)) {
                float high_7 = floor((packed_size / 4096.0));
                vec2 size = vec2((packed_size - (4096.0 * high_7)), high_7);
                place = ((in_.position.xy - corner) / size);
            }
            vec2 _e154 = place;
            vec4 _e156 = textureLod(_group_0_binding_2_fs, vec2(_e154), 0.0);
            under = _e156;
        } else {
            vec4 _e163 = texelFetch(_group_0_binding_2_fs, ivec2((in_.position.xy - corner)), 0);
            under = _e163;
        }
        vec4 _e168 = tinted;
        vec4 _e169 = under;
        vec4 _e173 = blend_tint(((packed_modes >> 5u) & 31), _e168, _e169, float((packed_modes >> 10u)));
        tinted = _e173;
    }
    position_1 = in_.position;
    if (false) {
        vec4 _e194 = tinted;
        vec4 _e195 = position_1;
        vec4 _e197 = dithered_placed(_e194, _e195.xy);
        tinted = _e197;
    } else {
        if (false) {
            vec4 _e216 = tinted;
            vec4 _e217 = position_1;
            vec4 _e219 = dithered_gradient(_e216, _e217.xy);
            tinted = _e219;
        } else {
            if (true) {
                vec4 _e227 = tinted;
                vec4 _e228 = position_1;
                vec4 _e230 = dithered(_e227, _e228.xy);
                tinted = _e230;
            }
        }
    }
    vec4 _e231 = tinted;
    _fs2p_location0 = _e231;
    return;
}

