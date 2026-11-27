// Particles: a three-layer drifting starfield. Each layer partitions the
// aspect-corrected plane into cells, hashes one star per cell, and draws a soft
// dot. Different layer drift speeds give the parallax.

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
    density: f32,      // offset 0
    speed: f32,        // offset 4
    parallax: f32,     // offset 8
    star_color: vec4<f32>, // offset 16
};
@group(0) @binding(1) var<uniform> params: Params;

// Classic 2D hash: cheap, bounded, and deterministic across drivers.
fn hash21(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2<f32>(123.34, 456.21));
    let d = dot(q, q) + 45.32;
    q = q + vec2<f32>(d, d);
    return fract(q.x * q.y);
}

fn hash22(p: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(hash21(p), hash21(p + vec2<f32>(17.3, 9.1)));
}

@fragment
fn fs_main(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let res = max(builtins.u_resolution, vec2<f32>(1.0));
    let uv = frag.xy / res;
    let aspect = res.x / res.y;
    let p = vec2<f32>((uv.x - 0.5) * aspect, uv.y - 0.5);
    let t = builtins.u_time * params.speed;

    // Dark blue backdrop with a soft horizontal "milky way" band.
    var col = vec3<f32>(0.020, 0.030, 0.060) * (1.0 - uv.y * 0.6);
    col += vec3<f32>(0.020, 0.025, 0.040) * exp(-abs(p.y * 3.0));

    for (var layer = 0; layer < 3; layer = layer + 1) {
        let li = f32(layer);
        let grid = 7.0 + li * 5.0;
        // Nearer layers drift faster sideways and a little vertically.
        let drift = vec2<f32>(
            t * (0.18 + li * 0.12) * params.parallax,
            t * 0.03 * li,
        );
        let pp = p * grid + drift;
        let cell = floor(pp);
        let local = fract(pp);
        // Star sits anywhere inside its cell, never on a shared edge.
        let star = vec2<f32>(0.25) + 0.5 * hash22(cell + vec2<f32>(li * 37.0));
        let d = length(local - star);
        let twinkle = 0.65 + 0.35 * sin(t * 1.7 + hash21(cell + vec2<f32>(5.0)) * 6.283);
        let dot = pow(1.0 - smoothstep(0.0, 0.20, d), 2.5) * twinkle;
        let brightness = (0.35 + 0.65 * hash21(cell + vec2<f32>(11.0))) / (1.0 + li * 0.35);
        col += params.star_color.rgb * dot * brightness * params.density;
    }

    return vec4<f32>(col, 1.0);
}
