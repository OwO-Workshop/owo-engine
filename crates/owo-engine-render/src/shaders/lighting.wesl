// OwO Engine Modular WESL: directional shadow PCF, smooth/flat/Gouraud shading helpers.

import package::common::safe_normalize;

fn sample_shadow_pcf(
    shadow_map: texture_depth_2d,
    shadow_sampler: sampler_comparison,
    light_clip: vec4<f32>,
    ndotl: f32,
    shadow_bias: f32,
    texel: f32,
) -> f32 {
    let ndc = light_clip.xyz / max(light_clip.w, 1e-6);
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    let in_bounds = uv.x >= 0.0 && uv.x <= 1.0 && uv.y >= 0.0 && uv.y <= 1.0 && ndc.z >= 0.0 && ndc.z <= 1.0;
    let slope_bias = shadow_bias * (1.0 + (1.0 - ndotl));
    let compare_depth = clamp(ndc.z - slope_bias, 0.0, 1.0);

    // 4-tap PCF in shadow texel space (always sampled uniformly to satisfy WebGPU control-flow rules).
    let s0 = textureSampleCompare(shadow_map, shadow_sampler, uv + vec2<f32>(-texel, -texel), compare_depth);
    let s1 = textureSampleCompare(shadow_map, shadow_sampler, uv + vec2<f32>( texel, -texel), compare_depth);
    let s2 = textureSampleCompare(shadow_map, shadow_sampler, uv + vec2<f32>(-texel,  texel), compare_depth);
    let s3 = textureSampleCompare(shadow_map, shadow_sampler, uv + vec2<f32>( texel,  texel), compare_depth);
    let vis = 0.25 * (s0 + s1 + s2 + s3);
    return select(1.0, vis, in_bounds);
}

// Compute hemisphere-aligned flat face normal from screen-space position derivatives.
fn compute_flat_normal(cam_rel_pos: vec3<f32>, fallback_normal: vec3<f32>) -> vec3<f32> {
    let raw_face = cross(dpdx(cam_rel_pos), dpdy(cam_rel_pos));
    let len_sq = dot(raw_face, raw_face);
    if (len_sq <= 1e-12) {
        return safe_normalize(fallback_normal);
    }
    let aligned = select(raw_face, -raw_face, dot(raw_face, fallback_normal) < 0.0);
    return aligned * inverseSqrt(len_sq);
}

// Select smooth (0), flat (1), or Gouraud (2) NdotL lighting term.
fn select_ndotl(
    shading_mode: f32,
    world_normal: vec3<f32>,
    cam_rel_pos: vec3<f32>,
    gouraud_ndotl: f32,
    to_light: vec3<f32>,
) -> f32 {
    // Evaluate derivatives uniformly before branching for strict WebGPU/Metal compliance.
    let flat_n = compute_flat_normal(cam_rel_pos, world_normal);
    if (shading_mode > 1.5) {
        return clamp(gouraud_ndotl, 0.0, 1.0);
    }
    if (shading_mode > 0.5) {
        return max(dot(flat_n, to_light), 0.0);
    }
    let smooth_n = safe_normalize(world_normal);
    return max(dot(smooth_n, to_light), 0.0);
}
