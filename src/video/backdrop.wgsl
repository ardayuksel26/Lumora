// Slow dark gradient with a soft head+shoulders silhouette: the look of a
// person tile whose camera is off. Pure math, no textures.

struct Params {
    // rgb: the person's color; a: 1.0 while speaking.
    color: vec4<f32>,
    // x: animation time (already includes the per-tile phase), y/z: widget size in physical px,
    // w: corner radius in physical px.
    t: vec4<f32>,
    // x: 1.0 when the render target is sRGB.
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: Params;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VsOut {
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
    let size = params.t.yz;
    let px = in.uv * size;
    let half = size * 0.5;
    let rad = min(params.t.w, min(half.x, half.y));
    let q = abs(px - half) - half + vec2(rad);
    let d = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - rad;
    let cov = clamp(0.5 - d, 0.0, 1.0);

    let tau = 6.2831853;
    let time = params.t.x;
    let speaking = params.color.a;
    let pulse = speaking * (0.5 + 0.5 * sin(time * 5.0));

    // Calm graphite gradient, tinted by the (desaturated) user colour, slowly flowing.
    let phase = (in.uv.x + in.uv.y * 0.5) * tau * 0.6 + time;
    let g = 0.5 + 0.5 * sin(phase);
    let base = params.color.rgb;
    let grey = vec3(dot(base, vec3(0.299, 0.587, 0.114)));
    let tint = mix(grey, base, 0.65);
    let graphite = vec3(0.085, 0.089, 0.100);
    var col = mix(graphite, tint, 0.14 + 0.20 * g);
    col = col * (1.0 + 0.06 * speaking + 0.08 * pulse);

    // Head + shoulders, in units of the tile height, with a soft edge.
    let p = (px - half) / size.y;
    let head = length(p - vec2(0.0, -0.09)) - 0.15;
    let body = length((p - vec2(0.0, 0.52)) / vec2(0.40, 0.34)) - 1.0;
    let soft = 1.5 / size.y + 0.006;
    let sd = min(head, body * 0.34);
    let mask = 1.0 - smoothstep(-soft, soft, sd);
    col = mix(col, vec3(1.0), (0.10 + 0.03 * pulse) * mask);

    var rgb = clamp(col, vec3(0.0), vec3(1.0));
    if (params.flags.x > 0.5) {
        rgb = srgb_to_linear(rgb);
    }
    return vec4(rgb * cov, cov);
}
