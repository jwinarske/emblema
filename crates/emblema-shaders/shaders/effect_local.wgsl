// A caller's fragment program that colors by where it is in the draw's own
// space, standing in for one in the tests.
//
// The fixture for the fourth varying, `local`: the point before the transform
// that placed the geometry, which is what upstream's `FlutterFragCoord()`
// returns and what no other varying here carries. `clip` is after the
// transform and `uv` is whatever the vertices sampled, so a picture this draws
// under a transform is right only if the mapping in the block's last three
// vectors was the inverse of that transform.
//
// It colors by `local / scale`, one channel per axis, with the scale the caller
// sets in the first geometry float. A ramp rather than a pattern because a
// ramp can be checked at any pixel by arithmetic, and a wrong mapping shows as
// a wrong number rather than as a shifted edge somebody has to find.
struct Paint {
    stops: array<vec4<f32>, 4>,
    offsets: vec4<f32>,
    geometry: vec4<f32>,
    to_local: array<vec4<f32>, 3>,
    params: vec4<f32>,
    recolor: array<vec4<f32>, 4>,
    filter_offset: vec4<f32>,
    filter_params: vec4<f32>,
};

@group(1) @binding(0) var<uniform> paint: Paint;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) clip: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) tint: vec4<f32>,
    @location(3) local: vec2<f32>,
};

// Present so the build emits a vertex stage for this source like any other.
// Nothing uses it: an effect's pipeline takes the renderer's own vertex stage,
// which is the one that writes `local`.
@vertex
fn vs_main(
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) tint: vec4<f32>,
) -> VertexOutput {
    var out: VertexOutput;
    out.position = vec4<f32>(position.xy, 0.0, position.z);
    out.clip = position;
    out.uv = uv;
    out.tint = tint;
    out.local = position.xy;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // Through a `var`, for the reason `effect.wgsl` gives: on a GC7000UL a
    // varying read directly arrives as the `position` builtin.
    var local: vec2<f32> = in.local;
    let ramp = clamp(local / paint.geometry.x, vec2<f32>(0.0), vec2<f32>(1.0));
    return vec4<f32>(ramp, 0.0, 1.0);
}
