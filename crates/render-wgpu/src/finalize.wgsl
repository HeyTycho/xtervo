// Final conversion from the internal opaque-color/coverage target to the
// straight-alpha RGBA frame that Slint imports as Unpremul.
//
// The internal target is cleared to `(theme.rgb, 0.0)` and every layer is
// composited with normal straight-alpha blending, so its RGB channels hold the
// exact opaque color the CPU renderer produces (glyphs/images blend over the
// theme color and become opaque). Its alpha channel accumulates source
// coverage: 0 only for pixels no layer touched. The final pass copies RGB and
// maps untouched pixels to the configured default background alpha while all
// painted pixels become fully opaque (alpha = 1), matching the CPU renderer's
// straight-alpha frame contract.

struct FinalizeUniform {
    size: vec2<f32>,
    background_alpha: f32,
    _padding: f32,
};

@group(0) @binding(0) var source_texture: texture_2d<f32>;
@group(0) @binding(1) var source_sampler: sampler;
@group(0) @binding(2) var<uniform> params: FinalizeUniform;

struct FinalizeOut {
    @builtin(position) position: vec4<f32>,
};

@vertex
fn vs_finalize(@builtin(vertex_index) index: u32) -> FinalizeOut {
    var out: FinalizeOut;
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    out.position = vec4<f32>(corners[index], 0.0, 1.0);
    return out;
}

@fragment
fn fs_finalize(input: FinalizeOut) -> @location(0) vec4<f32> {
    let uv = input.position.xy / params.size;
    let sample = textureSample(source_texture, source_sampler, uv);
    let alpha = select(params.background_alpha, 1.0, sample.a > 0.0);
    return vec4<f32>(sample.rgb, alpha);
}
