// NV12 (BT.709, limited range) -> RGB, aspect-fit inside the widget.

struct Params {
    // Video rect inside the widget, in 0..1 widget coordinates: x0, y0, x1, y1.
    rect: vec4<f32>,
    // x: 1.0 when the render target is an sRGB format (needs linear output).
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var y_tex: texture_2d<f32>;
@group(0) @binding(2) var uv_tex: texture_2d<f32>;
@group(0) @binding(3) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VsOut {
    // Fullscreen triangle covering the viewport (= the widget bounds).
    var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    var out: VsOut;
    let xy = p[i];
    out.pos = vec4(xy, 0.0, 1.0);
    out.uv = vec2((xy.x + 1.0) * 0.5, (1.0 - xy.y) * 0.5);
    return out;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + vec3(0.055)) / 1.055, vec3(2.4));
    return select(hi, lo, c <= vec3(0.04045));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let r = params.rect;
    if (in.uv.x < r.x || in.uv.x > r.z || in.uv.y < r.y || in.uv.y > r.w) {
        return vec4(0.0, 0.0, 0.0, 1.0);
    }
    let t = (in.uv - r.xy) / (r.zw - r.xy);
    let y = textureSampleLevel(y_tex, samp, t, 0.0).r;
    let uv = textureSampleLevel(uv_tex, samp, t, 0.0).rg;

    let yy = (y - 16.0 / 255.0) * (255.0 / 219.0);
    let cb = (uv.x - 128.0 / 255.0) * (255.0 / 224.0);
    let cr = (uv.y - 128.0 / 255.0) * (255.0 / 224.0);
    var rgb = vec3(
        yy + 1.5748 * cr,
        yy - 0.1873 * cb - 0.4681 * cr,
        yy + 1.8556 * cb,
    );
    rgb = clamp(rgb, vec3(0.0), vec3(1.0));
    if (params.flags.x > 0.5) {
        rgb = srgb_to_linear(rgb);
    }
    return vec4(rgb, 1.0);
}
