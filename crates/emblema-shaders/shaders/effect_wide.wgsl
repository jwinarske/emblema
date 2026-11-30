// A caller's fragment program whose floats are more than the material block
// holds, standing in for one in the tests.
//
// It reads them from the effect block, group 1, binding 1, which a runtime
// effect's floats travel in at their own length, up to `RUNTIME_FLOATS`
// (1,552, Flutter's limit for a fragment program). The block is declared at
// that whole length, and the colors are read from its two ends, so a test
// drawing them shows that every float of the range reached the program.
struct Effect {
    floats: array<vec4<f32>, 388>,
};

@group(1) @binding(1) var<uniform> effect: Effect;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) clip: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) tint: vec4<f32>,
};

// Present so the build emits a vertex stage for this source like any other.
// Nothing uses it, as for `effect.wgsl`.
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
    return out;
}

// Left of the threshold in the block's first float, its last vector's color;
// right of it, its second vector's. Through a `var`, as `effect.wgsl` says.
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    var clip: vec3<f32> = in.clip;
    let threshold = effect.floats[0].x;
    let color = select(effect.floats[1], effect.floats[387], clip.x / clip.z < threshold);
    return vec4<f32>(color.rgb * color.a, color.a);
}
