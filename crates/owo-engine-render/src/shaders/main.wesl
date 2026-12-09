// OwO Engine Modular WESL: main shadow + geometry passes composing common, lighting, and CLUT modules.

import package::common::{
    FrameUniform,
    PaletteUniform,
    RetroUniform,
    InstanceInput,
    unpack_i8,
    decode_octahedral,
    safe_normalize,
    transform_normal,
    instance_model_matrix,
    unpack_pos,
    apply_ps1_vertex_snap,
};
import package::lighting::{sample_shadow_pcf, select_ndotl};
import package::clut::sample_clut_palette_index;

@group(0) @binding(0) var<uniform> frame: FrameUniform;
@group(0) @binding(1) var<uniform> palette: PaletteUniform;
@group(0) @binding(2) var<uniform> retro: RetroUniform;

@group(1) @binding(0) var shadow_map: texture_depth_2d;
@group(1) @binding(1) var shadow_sampler: sampler_comparison;
@group(1) @binding(2) var clut_tex: texture_2d<u32>;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_normal: vec3<f32>,
    @location(1) light_clip: vec4<f32>,
    @location(2) @interpolate(flat) palette_idx: u32,
    @location(3) uv: vec2<f32>,
    @location(4) @interpolate(flat) vertex_flags: u32,
    @location(5) @interpolate(flat) palette_offset: u32,
    @location(6) cam_rel_pos: vec3<f32>,
    @location(7) gouraud_ndotl: f32,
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
    let uv = vec2<f32>(
        f32(packed.z & 0xFFu) / 255.0,
        f32((packed.z >> 8u) & 0xFFu) / 255.0,
    );
    let base_pal = (packed.z >> 16u) & 0xFFu;
    let flags = (packed.z >> 24u) & 0xFFu;
    let pal_off = u32(inst.inst_params.y) & 0xFFu;
    let pal_idx = (base_pal + pal_off) & 0xFFu;

    let model = instance_model_matrix(inst);
    let cam_rel_pos = model * vec4<f32>(local_pos, 1.0);
    let world_n = transform_normal(model, local_normal);
    let to_light = safe_normalize(-frame.light_dir_and_bias.xyz);

    var out: VsOut;
    out.clip_pos = apply_ps1_vertex_snap(frame.view_proj * cam_rel_pos, retro.snap_and_shading);
    out.world_normal = world_n;
    out.light_clip = frame.light_view_proj * cam_rel_pos;
    out.palette_idx = pal_idx;
    out.uv = uv;
    out.vertex_flags = flags;
    out.palette_offset = pal_off;
    out.cam_rel_pos = cam_rel_pos.xyz;
    out.gouraud_ndotl = max(dot(world_n, to_light), 0.0);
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
    let world_n = transform_normal(model, local_normal);
    let to_light = safe_normalize(-frame.light_dir_and_bias.xyz);

    var out: VsOut;
    out.clip_pos = apply_ps1_vertex_snap(frame.view_proj * cam_rel_pos, retro.snap_and_shading);
    out.world_normal = world_n;
    out.light_clip = frame.light_view_proj * cam_rel_pos;
    out.palette_idx = pal_idx;
    out.uv = vec2<f32>(0.0, 0.0);
    out.vertex_flags = 0u;
    out.palette_offset = pal_off;
    out.cam_rel_pos = cam_rel_pos.xyz;
    out.gouraud_ndotl = max(dot(world_n, to_light), 0.0);
    return out;
}

@fragment
fn fs_main(vs_in: VsOut) -> @location(0) vec4<f32> {
    var final_pal_idx = vs_in.palette_idx & 0xFFu;
    if ((vs_in.vertex_flags & 1u) != 0u) {
        final_pal_idx = sample_clut_palette_index(
            clut_tex,
            vs_in.uv,
            retro.clut_and_viewport.xy,
            vs_in.palette_offset,
        );
    }
    let base_color = palette.colors[final_pal_idx];
    let to_light = safe_normalize(-frame.light_dir_and_bias.xyz);
    let ndotl = select_ndotl(
        retro.snap_and_shading.w,
        vs_in.world_normal,
        vs_in.cam_rel_pos,
        vs_in.gouraud_ndotl,
        to_light,
    );
    let shadow = sample_shadow_pcf(
        shadow_map,
        shadow_sampler,
        vs_in.light_clip,
        ndotl,
        frame.light_dir_and_bias.w,
        frame.shadow_params.x,
    );
    let ambient = frame.light_color_and_ambient.w;
    let lit = base_color.rgb * (ambient + frame.light_color_and_ambient.rgb * ndotl * shadow);
    return vec4<f32>(lit, base_color.a);
}
