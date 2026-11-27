// Fullscreen triangle vertex stage for user shader packs.
//
// The three vertices cover the whole viewport with one oversized triangle, so
// there is no vertex buffer and no quad index buffer. Fragment entry points are
// supplied by the pack; this module is only the vertex stage.

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(index & 2u) * 2.0 - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}
