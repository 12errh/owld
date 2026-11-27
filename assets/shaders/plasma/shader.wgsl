// Plasma: the classic four-sine field with a sinusoidal domain warp. The sum is
// normalised to [-1, 1], then mapped through a cosine palette.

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
    time_scale: f32,   // offset 0
    scale: f32,        // offset 4
    warp: f32,         // offset 8
    tint: vec4<f32>,   // offset 16
    contrast: f32,     // offset 32
};
@group(0) @binding(1) var<uniform> params: Params;

@fragment
fn fs_main(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let res = max(builtins.u_resolution, vec2<f32>(1.0));
    let uv = frag.xy / res;
    let aspect = res.x / res.y;
    let p = vec2<f32>((uv.x - 0.5) * aspect, uv.y - 0.5);
    let t = builtins.u_time * params.time_scale;
    let s = params.scale;

    // Warp the sample point with two slow sine waves before the field.
    let q = p + params.warp * 0.18 * vec2<f32>(
        sin(p.y * 4.0 + t * 0.9),
        cos(p.x * 3.0 - t * 0.7),
    );

    var v = sin(q.x * s + t * 0.7)
        + sin(q.y * s * 0.85 - t * 0.55)
        + sin((q.x + q.y) * s * 0.6 + t * 0.9)
        + sin(length(q + vec2<f32>(sin(t * 0.3), cos(t * 0.4)) * 0.6) * s * 1.3 - t * 0.4);
    v = v * 0.25;

    let col = 0.5 + 0.5 * cos(vec3<f32>(0.0, 2.1, 4.2) + v * 6.28318 + t * 0.15);
    let shaped = pow(clamp(col * params.tint.rgb, vec3<f32>(0.0), vec3<f32>(1.0)),
                     vec3<f32>(params.contrast));
    return vec4<f32>(shaped, 1.0);
}
