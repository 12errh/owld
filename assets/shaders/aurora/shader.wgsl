// Aurora: a few gaussian "ribbons" whose centrelines are sums of slow waves.
// Every term is a pure function of u_time, so frames are deterministic and
// independent of frame rate.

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
    speed: f32,       // offset 0
    intensity: f32,   // offset 4
    tint: vec4<f32>,  // offset 16 (vec4 aligns to 16)
    bands: i32,       // offset 32
};
@group(0) @binding(1) var<uniform> params: Params;

@fragment
fn fs_main(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let res = max(builtins.u_resolution, vec2<f32>(1.0));
    let uv = frag.xy / res;
    let aspect = res.x / res.y;
    // Centre the field in aspect-corrected coordinates so ribbons keep their
    // shape on any output size.
    let p = vec2<f32>((uv.x - 0.5) * aspect, uv.y - 0.5);
    let t = builtins.u_time * params.speed;

    var col = vec3<f32>(0.0);
    let count = clamp(params.bands, 1, 8);
    for (var i = 0; i < count; i = i + 1) {
        let fi = f32(i);
        let phase = fi * 1.7;
        // Centreline: two low-frequency waves, each band a little different.
        let centre = 0.10 * sin(p.x * (1.4 + fi * 0.45) + t * (0.25 + fi * 0.07) + phase)
            + 0.05 * cos(p.x * (2.7 - fi * 0.20) - t * 0.18 + phase * 1.3);
        // Gaussian falloff across the ribbon gives a soft, glowing edge
        // without any derivative-based filtering.
        let width = 0.035 + 0.012 * fi;
        let d = p.y - centre;
        let ribbon = exp(-d * d / (width * width));
        // Ribbons fade out towards the bottom of the frame.
        let sky = smoothstep(0.55, -0.35, p.y);
        // Per-band palette from a cosine palette; phase shifts the hue.
        let palette = 0.5 + 0.5 * cos(vec3<f32>(phase, phase + 2.1, phase + 4.2) + t * 0.20);
        col += palette * ribbon * sky * (0.85 - 0.08 * fi);
    }

    // A faint cool veil keeps the night sky from being pure black.
    col += vec3<f32>(0.015, 0.025, 0.045) * (1.0 - uv.y);
    col = col * params.tint.rgb * params.intensity;
    col = pow(max(col, vec3<f32>(0.0)), vec3<f32>(0.85));
    return vec4<f32>(col, 1.0);
}
