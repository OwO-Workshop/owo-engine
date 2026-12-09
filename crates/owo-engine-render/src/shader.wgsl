// OwO Engine Core WGSL Shader:
// - Unpacks 12B (`PackedVertex12`, vec3<u32>) and 8B (`PackedVertex8`, vec2<u32>) integer vertices
// - Camera-relative instanced transforms (I48F16 rebasing done on CPU before upload)
// - 256-entry 1D Palette LUT lookup
// - Texel-snapped directional shadow map sampling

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

@group(0) @binding(0) var<uniform> frame: FrameUniform;
@group(0) @binding(1) var<uniform> palette: PaletteUniform;

@group(1) @binding(0) var shadow_map: texture_depth_2d;
@group(1) @binding(1) var shadow_sampler: sampler_comparison;

struct InstanceInput {
    @location(1) model_col0: vec4<f32>,
    @location(2) model_col1: vec4<f32>,
    @location(3) model_col2: vec4<f32>,
    @location(4) model_col3: vec4<f32>,
    @location(5) inst_params: vec4<f32>, // x = quant_scale, y = palette_offset, zw = reserved
}

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_normal: vec3<f32>,
    @location(1) light_clip: vec4<f32>,
    @location(2) @interpolate(flat) palette_idx: u32,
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

@vertex
fn vs_shadow_12(
    @location(0) packed: vec3<u32>,
    inst: InstanceInput,
) -> @builtin(position) vec4<f32> {
    let local_pos = unpack_pos(packed.x, packed.y, inst.inst_params.x);
    let model = instance_model_matrix(inst);
    let cam_rel_pos = model * vec4<f32>(local_pos, 1.0);
    return frame.light_view_proj * cam_rel_pos;
}

@vertex
fn vs_shadow_8(
    @location(0) packed: vec2<u32>,
    inst: InstanceInput,
) -> @builtin(position) vec4<f32> {
    let local_pos = unpack_pos(packed.x, packed.y, inst.inst_params.x);
    let model = instance_model_matrix(inst);
    let cam_rel_pos = model * vec4<f32>(local_pos, 1.0);
    return frame.light_view_proj * cam_rel_pos;
}

@vertex
fn vs_main_12(
    @location(0) packed: vec3<u32>,
    inst: InstanceInput,
) -> VsOut {
    let local_pos = unpack_pos(packed.x, packed.y, inst.inst_params.x);
    let oct = vec2<f32>(
        clamp(unpack_i8(packed.y, 16u) / 127.0, -1.0, 1.0),
        clamp(unpack_i8(packed.y, 24u) / 127.0, -1.0, 1.0),
    );
    let local_normal = decode_octahedral(oct);
    let base_pal = (packed.z >> 16u) & 0xFFu;
    let pal_off = u32(inst.inst_params.y) & 0xFFu;
    let pal_idx = (base_pal + pal_off) & 0xFFu;

    let model = instance_model_matrix(inst);
    let cam_rel_pos = model * vec4<f32>(local_pos, 1.0);

    var out: VsOut;
    out.clip_pos = frame.view_proj * cam_rel_pos;
    out.world_normal = transform_normal(model, local_normal);
    out.light_clip = frame.light_view_proj * cam_rel_pos;
    out.palette_idx = pal_idx;
    return out;
}

@vertex
fn vs_main_8(
    @location(0) packed: vec2<u32>,
    inst: InstanceInput,
) -> VsOut {
    let local_pos = unpack_pos(packed.x, packed.y, inst.inst_params.x);
    let n_packed = (packed.y >> 16u) & 0xFFu;
    let qx = f32(n_packed & 0x0Fu) / 15.0;
    let qy = f32((n_packed >> 4u) & 0x0Fu) / 15.0;
    let local_normal = decode_octahedral(vec2<f32>(qx * 2.0 - 1.0, qy * 2.0 - 1.0));
    let base_pal = (packed.y >> 24u) & 0xFFu;
    let pal_off = u32(inst.inst_params.y) & 0xFFu;
    let pal_idx = (base_pal + pal_off) & 0xFFu;

    let model = instance_model_matrix(inst);
    let cam_rel_pos = model * vec4<f32>(local_pos, 1.0);

    var out: VsOut;
    out.clip_pos = frame.view_proj * cam_rel_pos;
    out.world_normal = transform_normal(model, local_normal);
    out.light_clip = frame.light_view_proj * cam_rel_pos;
    out.palette_idx = pal_idx;
    return out;
}

fn sample_shadow(light_clip: vec4<f32>, ndotl: f32) -> f32 {
    let ndc = light_clip.xyz / max(light_clip.w, 1e-6);
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    let in_bounds = uv.x >= 0.0 && uv.x <= 1.0 && uv.y >= 0.0 && uv.y <= 1.0 && ndc.z >= 0.0 && ndc.z <= 1.0;
    let slope_bias = frame.light_dir_and_bias.w * (1.0 + (1.0 - ndotl));
    let compare_depth = clamp(ndc.z - slope_bias, 0.0, 1.0);
    let texel = frame.shadow_params.x;

    // 4-tap PCF in shadow texel space (always sampled uniformly to satisfy WebGPU control-flow rules).
    let s0 = textureSampleCompare(shadow_map, shadow_sampler, uv + vec2<f32>(-texel, -texel), compare_depth);
    let s1 = textureSampleCompare(shadow_map, shadow_sampler, uv + vec2<f32>( texel, -texel), compare_depth);
    let s2 = textureSampleCompare(shadow_map, shadow_sampler, uv + vec2<f32>(-texel,  texel), compare_depth);
    let s3 = textureSampleCompare(shadow_map, shadow_sampler, uv + vec2<f32>( texel,  texel), compare_depth);
    let vis = 0.25 * (s0 + s1 + s2 + s3);
    return select(1.0, vis, in_bounds);
}

@fragment
fn fs_main(vs_in: VsOut) -> @location(0) vec4<f32> {
    let base_color = palette.colors[vs_in.palette_idx & 0xFFu];
    let n = safe_normalize(vs_in.world_normal);
    let to_light = safe_normalize(-frame.light_dir_and_bias.xyz);
    let ndotl = max(dot(n, to_light), 0.0);
    let shadow = sample_shadow(vs_in.light_clip, ndotl);
    let ambient = frame.light_color_and_ambient.w;
    let lit = base_color.rgb * (ambient + frame.light_color_and_ambient.rgb * ndotl * shadow);
    return vec4<f32>(lit, base_color.a);
}
