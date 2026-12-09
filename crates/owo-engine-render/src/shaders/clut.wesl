// OwO Engine Modular WESL: indexed 4-bit/8-bit CLUT texture sampling (`Nearest` only).

// Fetch exact nearest CLUT index from an `R8Uint` indexed texture and apply palette offset.
fn sample_clut_palette_index(
    clut_tex: texture_2d<u32>,
    uv: vec2<f32>,
    clut_dims: vec2<f32>,
    palette_offset: u32,
) -> u32 {
    let max_coord = vec2<i32>(max(i32(clut_dims.x) - 1, 0), max(i32(clut_dims.y) - 1, 0));
    let clamped_uv = clamp(uv, vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0));
    let texel = clamp(vec2<i32>(floor(clut_dims * clamped_uv)), vec2<i32>(0, 0), max_coord);
    let idx = textureLoad(clut_tex, texel, 0).r;
    return (idx + palette_offset) & 0xFFu;
}
