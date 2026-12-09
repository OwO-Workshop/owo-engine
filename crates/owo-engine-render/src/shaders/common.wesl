// OwO Engine Modular WESL: shared uniforms, vertex unpacking, and PS1 clip-space vertex snap.

struct FrameUniform {
    view_proj: mat4x4<f32>,
    light_view_proj: mat4x4<f32>,
    light_dir_and_bias: vec4<f32>,      // xyz = normalized direction toward scene, w = shadow bias
    light_color_and_ambient: vec4<f32>, // xyz = linear light color * intensity, w = ambient
    shadow_params: vec4<f32>,           // x = 1.0 / shadow_map_size, yzw = reserved
}

struct PaletteUniform {
    colors: array<vec4<f32>, 256>,
}

struct RetroUniform {
    snap_and_shading: vec4<f32>,         // x = ps1_snap (0/1), yz = snap_grid, w = shading_mode (0=Smooth,1=Flat,2=Gouraud)
    dither_and_outline: vec4<f32>,       // x = bayer_dither (0/1), y = strength, z = color_steps, w = outlines (0/1)
    outline_color_and_thresh: vec4<f32>, // xyz = outline linear RGB, w = depth threshold
    clut_and_viewport: vec4<f32>,        // xy = clut_dims, zw = internal_dims
}

struct InstanceInput {
    @location(1) model_col0: vec4<f32>,
    @location(2) model_col1: vec4<f32>,
    @location(3) model_col2: vec4<f32>,
    @location(4) model_col3: vec4<f32>,
    @location(5) inst_params: vec4<f32>, // x = quant_scale, y = palette_offset, zw = reserved
}

fn unpack_i16(word: u32, shift: u32) -> f32 {
    let raw = i32((word >> shift) & 0xFFFFu);
    let signed_val = (raw << 16u) >> 16u;
    return f32(signed_val);
}

fn unpack_i8(word: u32, shift: u32) -> f32 {
    let raw = i32((word >> shift) & 0xFFu);
    let signed_val = (raw << 24u) >> 24u;
    return f32(signed_val);
}

fn decode_octahedral(oct: vec2<f32>) -> vec3<f32> {
    var x = oct.x;
    var y = oct.y;
    let z = 1.0 - abs(x) - abs(y);
    if (z < 0.0) {
        let sx = select(-1.0, 1.0, x >= 0.0);
        let sy = select(-1.0, 1.0, y >= 0.0);
        let old_x = x;
        x = (1.0 - abs(y)) * sx;
        y = (1.0 - abs(old_x)) * sy;
    }
    return normalize(vec3<f32>(x, y, z));
}

fn safe_normalize(v: vec3<f32>) -> vec3<f32> {
    let len_sq = dot(v, v);
    if (len_sq > 1e-12) {
        return v * inverseSqrt(len_sq);
    }
    return vec3<f32>(0.0, 1.0, 0.0);
}

// Since model = R * diag(sx, sy, sz), the inverse-transpose normal matrix is
// [col0 / |col0|^2, col1 / |col1|^2, col2 / |col2|^2], handling non-uniform scale cleanly.
fn transform_normal(model: mat4x4<f32>, local_normal: vec3<f32>) -> vec3<f32> {
    let c0 = model[0].xyz;
    let c1 = model[1].xyz;
    let c2 = model[2].xyz;
    let n0 = c0 / max(dot(c0, c0), 1e-12);
    let n1 = c1 / max(dot(c1, c1), 1e-12);
    let n2 = c2 / max(dot(c2, c2), 1e-12);
    return safe_normalize(mat3x3<f32>(n0, n1, n2) * local_normal);
}

fn instance_model_matrix(inst: InstanceInput) -> mat4x4<f32> {
    return mat4x4<f32>(inst.model_col0, inst.model_col1, inst.model_col2, inst.model_col3);
}

fn unpack_pos(w0: u32, w1: u32, quant_scale: f32) -> vec3<f32> {
    return vec3<f32>(
        unpack_i16(w0, 0u),
        unpack_i16(w0, 16u),
        unpack_i16(w1, 0u),
    ) * quant_scale;
}

// PS1 clip-space vertex snapping onto the configured virtual pixel grid.
fn apply_ps1_vertex_snap(clip_pos: vec4<f32>, snap_and_shading: vec4<f32>) -> vec4<f32> {
    if (snap_and_shading.x > 0.5 && clip_pos.w > 1e-6) {
        let half_grid = max(snap_and_shading.yz * 0.5, vec2<f32>(8.0, 8.0));
        let ndc = clip_pos.xy / clip_pos.w;
        let snapped_ndc = floor(ndc * half_grid + vec2<f32>(0.5, 0.5)) / half_grid;
        return vec4<f32>(snapped_ndc * clip_pos.w, clip_pos.z, clip_pos.w);
    }
    return clip_pos;
}
