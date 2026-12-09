// OwO Engine Modular WESL: Retro Stylization fullscreen post-process pass.
// - Crisp Nearest upscale from 320x240 / 640x360 internal framebuffer
// - 4-neighbor depth-discontinuity silhouette outlines
// - 4x4 Bayer ordered dithering + RGB color quantization

import package::common::RetroUniform;

@group(0) @binding(0) var<uniform> retro: RetroUniform;
@group(0) @binding(1) var scene_color: texture_2d<f32>;
@group(0) @binding(2) var scene_sampler: sampler;
@group(0) @binding(3) var scene_depth: texture_depth_2d;

struct PostVsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_retro_post(@builtin(vertex_index) vid: u32) -> PostVsOut {
    var pos = vec2<f32>(-1.0, -1.0);
    if (vid == 1u) {
        pos = vec2<f32>(3.0, -1.0);
    } else if (vid == 2u) {
        pos = vec2<f32>(-1.0, 3.0);
    }
    var out: PostVsOut;
    out.clip_pos = vec4<f32>(pos, 0.0, 1.0);
    out.uv = vec2<f32>(pos.x * 0.5 + 0.5, 0.5 - pos.y * 0.5);
    return out;
}

fn bayer_4x4(x: u32, y: u32) -> f32 {
    let idx = ((y & 3u) << 2u) | (x & 3u);
    var table = array<f32, 16>(
         0.0,  8.0,  2.0, 10.0,
        12.0,  4.0, 14.0,  6.0,
         3.0, 11.0,  1.0,  9.0,
        15.0,  7.0, 13.0,  5.0,
    );
    return table[idx] / 16.0 - 0.5;
}

@fragment
fn fs_retro_post(vs_in: PostVsOut) -> @location(0) vec4<f32> {
    let sampled = textureSample(scene_color, scene_sampler, vs_in.uv);
    var rgb = sampled.rgb;

    let dims = max(retro.clut_and_viewport.zw, vec2<f32>(1.0, 1.0));
    let max_coord = vec2<i32>(max(i32(dims.x) - 1, 0), max(i32(dims.y) - 1, 0));
    let px = clamp(vec2<i32>(floor(vs_in.uv * dims)), vec2<i32>(0, 0), max_coord);

    if (retro.dither_and_outline.w > 0.5) {
        let dc = textureLoad(scene_depth, px, 0);
        let dl = textureLoad(scene_depth, clamp(px + vec2<i32>(-1, 0), vec2<i32>(0, 0), max_coord), 0);
        let dr = textureLoad(scene_depth, clamp(px + vec2<i32>( 1, 0), vec2<i32>(0, 0), max_coord), 0);
        let du = textureLoad(scene_depth, clamp(px + vec2<i32>( 0,-1), vec2<i32>(0, 0), max_coord), 0);
        let dd = textureLoad(scene_depth, clamp(px + vec2<i32>( 0, 1), vec2<i32>(0, 0), max_coord), 0);
        let edge = max(max(abs(dc - dl), abs(dc - dr)), max(abs(dc - du), abs(dc - dd)));
        if (edge > retro.outline_color_and_thresh.w) {
            rgb = retro.outline_color_and_thresh.xyz;
        }
    }

    if (retro.dither_and_outline.x > 0.5) {
        let steps = max(retro.dither_and_outline.z, 2.0);
        let denom = steps - 1.0;
        let threshold = bayer_4x4(u32(px.x), u32(px.y)) * retro.dither_and_outline.y / steps;
        let dithered = clamp(rgb + vec3<f32>(threshold, threshold, threshold), vec3<f32>(0.0), vec3<f32>(1.0));
        rgb = floor(dithered * denom + vec3<f32>(0.5, 0.5, 0.5)) / denom;
    }

    return vec4<f32>(rgb, sampled.a);
}
