// NV12 (BT.709, limited range) -> RGB inside a rounded rect of the widget.
// Supports aspect-fit or cover (crop), horizontal mirroring and an optional
// "ambient" glow around the video that reuses the same textures.

struct Params {
    // Video rect inside the widget, in 0..1 widget coordinates: x0, y0, x1, y1.
    rect: vec4<f32>,
    // Texture sub-rect shown inside `rect`: u0, v0, u1, v1 (u0 > u1 mirrors).
    crop: vec4<f32>,
    // x: 1.0 when the render target is an sRGB format (needs linear output).
    // y: corner radius in physical pixels.
    // z: ambient glow strength 0..1.
    // w: 1.0 = fill everything outside the video with opaque black (main stream).
    flags: vec4<f32>,
    // x, y: widget size in physical pixels. z: reach of the ambient glow in pixels.
    size: vec4<f32>,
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

fn yuv_at(t: vec2<f32>) -> vec3<f32> {
    let y = textureSampleLevel(y_tex, samp, t, 0.0).r;
    let uv = textureSampleLevel(uv_tex, samp, t, 0.0).rg;
    let yy = (y - 16.0 / 255.0) * (255.0 / 219.0);
    let cb = (uv.x - 128.0 / 255.0) * (255.0 / 224.0);
    let cr = (uv.y - 128.0 / 255.0) * (255.0 / 224.0);
    return clamp(vec3(
        yy + 1.5748 * cr,
        yy - 0.1873 * cb - 0.4681 * cr,
        yy + 1.8556 * cb,
    ), vec3(0.0), vec3(1.0));
}

fn tex_coord(t: vec2<f32>) -> vec2<f32> {
    return mix(params.crop.xy, params.crop.zw, clamp(t, vec2(0.0), vec2(1.0)));
}

fn finish(c: vec3<f32>) -> vec3<f32> {
    if (params.flags.x > 0.5) {
        return srgb_to_linear(c);
    }
    return c;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let size = params.size.xy;
    let px = in.uv * size;
    let rmin = params.rect.xy * size;
    let rmax = params.rect.zw * size;
    let half = (rmax - rmin) * 0.5;
    let center = (rmin + rmax) * 0.5;
    let rad = min(params.flags.y, min(half.x, half.y));
    let q = abs(px - center) - half + vec2(rad);
    let d = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - rad;
    let cov = clamp(0.5 - d, 0.0, 1.0);

    // Background behind / around the video.
    var bg = vec3(0.0);
    var bg_a = params.flags.w;
    if (cov < 1.0 && params.flags.z > 0.0 && d > 0.0) {
        let np = clamp(px, rmin, rmax);
        let dist = length(px - np);
        let f = exp(-dist / max(params.size.z, 1.0) * 2.6) * params.flags.z;
        let t0 = (np - rmin) / max(rmax - rmin, vec2(1.0));
        var acc = vec3(0.0);
        for (var j = -1; j <= 1; j = j + 1) {
            for (var i = -1; i <= 1; i = i + 1) {
                acc = acc + yuv_at(tex_coord(t0 + vec2(f32(i), f32(j)) * 0.09));
            }
        }
        let g = acc / 9.0;
        let luma = dot(g, vec3(0.2126, 0.7152, 0.0722));
        bg = mix(vec3(luma), g, 1.35) * f;
        bg_a = 1.0;
    }

    var fg = vec3(0.0);
    if (cov > 0.0) {
        let t = (px - rmin) / max(rmax - rmin, vec2(1.0));
        fg = yuv_at(tex_coord(t));
    }
    let a = cov + bg_a * (1.0 - cov);
    // Premultiplied output.
    let rgb = finish(fg) * cov + finish(bg) * bg_a * (1.0 - cov);
    return vec4(rgb, a);
}
