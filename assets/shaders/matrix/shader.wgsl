// Matrix: falling "glyph" columns. There is no font texture: every 3x5 block
// grid picks lit cells from a per-cell hash, which reads as procedural glyphs at
// wallpaper scale. Each column has its own hash-derived speed and phase.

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
    speed: f32,      // offset 0
    cell: i32,       // offset 4 (glyph cell size in pixels)
    trail: f32,      // offset 8
    color: vec4<f32>, // offset 16
};
@group(0) @binding(1) var<uniform> params: Params;

fn hash21(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2<f32>(123.34, 456.21));
    q = q + vec2<f32>(dot(q, q) + 45.32);
    return fract(q.x * q.y);
}

@fragment
fn fs_main(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let res = max(builtins.u_resolution, vec2<f32>(1.0));
    let cell_px = f32(clamp(params.cell, 8, 28));
    let pix = frag.xy / cell_px;
    let rows_total = max(res.y / cell_px, 1.0);
    let col = floor(pix.x);

    // One speed and phase per column, plus a hash-derived offset so columns do
    // not start in lockstep.
    let r = hash21(vec2<f32>(col + 0.5, 7.3));
    let fall = builtins.u_time * params.speed * (0.6 + r * 1.8) + r * 53.0;
    let gy = pix.y - fall;
    let row = floor(gy);
    let local = vec2<f32>(fract(pix.x), fract(gy));

    // Per-cell glyph id, then a 3x5 grid of lit/unlit hash bits inside it.
    let glyph = hash21(vec2<f32>(col, row) + 0.37);
    let g = floor(local * vec2<f32>(3.0, 5.0));
    let bit = hash21(vec2<f32>(col * 3.0 + g.x, row * 5.0 + g.y) + glyph * 19.0);
    let lit = step(0.45, bit);

    // Small margins around each pseudo-glyph so cells read as separate symbols.
    let inside =
        step(0.12, local.x) * step(local.x, 0.88) *
        step(0.12, local.y) * step(local.y, 0.88);

    // Normalised position in the column period; 0 is the newest (brightest) row.
    let cy = fract(gy / rows_total);
    let glow = pow(clamp(1.0 - cy, 0.0, 1.0), params.trail * 0.6);
    let head = smoothstep(0.04, 0.0, cy);

    let brightness = inside * lit * (0.25 + 0.90 * glow) + head * lit * 0.90;
    var rgb = params.color.rgb * brightness;
    // Deep green-black background, slightly brighter towards the top.
    rgb += vec3<f32>(0.012, 0.020, 0.014) * (1.0 - 0.5 * (frag.y / res.y));
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
