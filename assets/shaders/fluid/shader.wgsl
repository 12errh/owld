// Fluid: domain-warped value-noise fBm. The first noise pass displaces the
// sample point, the second paints the flow, and a slow drift keeps it moving
// without any stored state.

struct Builtins {
    u_time: f32,
    u_fps: f32,
    u_resolution: vec2<f32>,
    u_cursor: vec2<f32>,
    u_cursor_active: u32,
    _pad: u32,
};
@group(0) @binding(0) var<uniform> builtins: Builtins;

struct Params {
    speed: f32,        // offset 0
    warp: f32,         // offset 4
    scale: f32,        // offset 8
    color_a: vec4<f32>, // offset 16
    color_b: vec4<f32>, // offset 32
};
@group(0) @binding(1) var<uniform> params: Params;

fn hash21(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2<f32>(127.1, 311.7));
    q = q + vec2<f32>(dot(q, q) + 45.32);
    return fract(q.x * q.y);
}

// Bilinear value noise with smoothstep interpolation.
fn value_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

fn fbm(p: vec2<f32>) -> f32 {
    var sum = 0.0;
    var amp = 0.5;
    var q = p;
    // Four octaves is enough detail for a 640x360 preview without aliasing.
    for (var i = 0; i < 4; i = i + 1) {
        sum += amp * value_noise(q);
        q = q * 2.03 + vec2<f32>(1.7, -2.3);
        amp *= 0.5;
    }
    return sum;
}

@fragment
fn fs_main(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let res = max(builtins.u_resolution, vec2<f32>(1.0));
    let uv = frag.xy / res;
    let aspect = res.x / res.y;
    let p = vec2<f32>((uv.x - 0.5) * aspect, uv.y - 0.5);
    let t = builtins.u_time * params.speed;

    let base = p * params.scale + vec2<f32>(t * 0.15, -t * 0.10);

    // First warp: two independent fBm fields offset from each other.
    let q = vec2<f32>(fbm(base), fbm(base + vec2<f32>(5.2, 1.3)));

    // Second warp uses q, which is what makes the flow look folded rather than
    // merely noisy.
    let r = vec2<f32>(
        fbm(base + 4.0 * q + vec2<f32>(1.7, 9.2) + t * 0.05),
        fbm(base + 4.0 * q + vec2<f32>(8.3, 2.8)),
    );
    let n = clamp(fbm(base + 4.0 * r * params.warp), 0.0, 1.0);

    let shape = smoothstep(0.20, 0.80, n);
    var col = mix(params.color_a.rgb, params.color_b.rgb, shape);
    // Thin bright filaments where the field crosses its midpoint.
    let filament = pow(clamp(1.0 - abs(n * 2.0 - 1.0), 0.0, 1.0), 6.0);
    col += vec3<f32>(0.35, 0.30, 0.25) * filament;
    // Gentle vignette ties the flow to the frame.
    let vignette = smoothstep(1.15, 0.25, length(p));
    col *= 0.55 + 0.45 * vignette;

    return vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
