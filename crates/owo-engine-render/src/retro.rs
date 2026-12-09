//! Built-In Retro Stylization Suite (`RNDR-03`): render-only PS1 vertex snap,
//! flat/Gouraud shading, 4x4 Bayer ordered dithering + color quantization,
//! depth outlines, and crisp internal low-res pass (`320x240` / `640x360`).
//!
//! Strictly render-only: zero effect on simulation state or determinism hashes.

use bytemuck::{Pod, Zeroable};

/// Shading mode for the Built-In Retro Stylization Suite.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ShadingMode {
    /// Per-fragment interpolated vertex normals (default, matches `RNDR-02`).
    #[default]
    Smooth = 0,
    /// Per-triangle flat shading via screen-space derivatives (`dpdx`/`dpdy`).
    Flat = 1,
    /// Per-vertex PS1/N64 Gouraud lighting interpolated across the triangle.
    Gouraud = 2,
}

impl ShadingMode {
    #[inline]
    pub const fn as_f32(self) -> f32 {
        match self {
            Self::Smooth => 0.0,
            Self::Flat => 1.0,
            Self::Gouraud => 2.0,
        }
    }
}

/// Internal low-resolution render target preset (upscaled with `FilterMode::Nearest`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LowResMode {
    /// Render at the native output viewport resolution (default).
    #[default]
    Native = 0,
    /// Classic PS1/N64 4:3 internal framebuffer (`320x240`).
    Res320x240 = 1,
    /// Crisp 16:9 retro internal framebuffer (`640x360`).
    Res640x360 = 2,
}

impl LowResMode {
    /// Resolve the internal color/depth target dimensions for a given output viewport.
    #[inline]
    pub const fn internal_resolution(self, output_viewport: [u32; 2]) -> [u32; 2] {
        match self {
            Self::Native => output_viewport,
            Self::Res320x240 => [320, 240],
            Self::Res640x360 => [640, 360],
        }
    }
}

/// Render-only configuration for the Built-In Retro Stylization Suite.
///
/// [`RetroStylizationConfig::default()`] disables all retro post-processing so existing
/// `RNDR-02` scenes incur zero extra render passes or draw calls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetroStylizationConfig {
    /// Enable PS1-style clip-space vertex snapping to `ps1_snap_grid`.
    pub ps1_vertex_snap: bool,
    /// Virtual pixel grid for PS1 vertex snapping (default `[320, 240]`, clamped to `[16, 4096]`).
    pub ps1_snap_grid: [u32; 2],
    /// Surface shading model (`Smooth`, `Flat`, or `Gouraud`).
    pub shading_mode: ShadingMode,
    /// Enable 4x4 Bayer ordered dithering + RGB color quantization in the post pass.
    pub bayer_dither: bool,
    /// Bayer dither intensity multiplier (default `1.0`, clamped to `[0.0, 2.0]`).
    pub dither_strength: f32,
    /// Per-channel color quantization steps when `bayer_dither` is enabled (default `32` = RGB555, clamped `[2, 255]`).
    pub color_quantize_steps: u8,
    /// Enable depth-discontinuity silhouette outlines in the post pass.
    pub outlines: bool,
    /// Depth difference threshold for outlines (default `0.002`, clamped `[0.0001, 0.5]`).
    pub outline_depth_threshold: f32,
    /// Linear RGB outline tint (default dark charcoal `[0.04, 0.04, 0.06]`).
    pub outline_color: [f32; 3],
    /// Internal low-resolution render target preset (`Native`, `320x240`, or `640x360`).
    pub low_res_mode: LowResMode,
}

impl Default for RetroStylizationConfig {
    fn default() -> Self {
        Self {
            ps1_vertex_snap: false,
            ps1_snap_grid: [320, 240],
            shading_mode: ShadingMode::Smooth,
            bayer_dither: false,
            dither_strength: 1.0,
            color_quantize_steps: 32,
            outlines: false,
            outline_depth_threshold: 0.002,
            outline_color: [0.04, 0.04, 0.06],
            low_res_mode: LowResMode::Native,
        }
    }
}

impl RetroStylizationConfig {
    /// Authentic PS1 preset: `320x240` low-res, vertex snap, Gouraud shading, 4x4 Bayer RGB555 dither.
    pub const fn preset_ps1() -> Self {
        Self {
            ps1_vertex_snap: true,
            ps1_snap_grid: [320, 240],
            shading_mode: ShadingMode::Gouraud,
            bayer_dither: true,
            dither_strength: 1.0,
            color_quantize_steps: 32,
            outlines: false,
            outline_depth_threshold: 0.002,
            outline_color: [0.04, 0.04, 0.06],
            low_res_mode: LowResMode::Res320x240,
        }
    }

    /// Returns `true` when any post-process feature requires the internal target + fullscreen pass.
    #[inline]
    pub const fn needs_post_pass(&self) -> bool {
        self.bayer_dither || self.outlines || !matches!(self.low_res_mode, LowResMode::Native)
    }

    /// Resolve internal rendering dimensions for the active [`LowResMode`].
    #[inline]
    pub const fn internal_resolution(&self, output_viewport: [u32; 2]) -> [u32; 2] {
        self.low_res_mode.internal_resolution(output_viewport)
    }

    /// Pack into the 64-byte `std140`-aligned [`GpuRetroUniform`] with finite sanitized values.
    pub fn to_gpu_uniform(&self, clut_dims: [u32; 2], internal_dims: [u32; 2]) -> GpuRetroUniform {
        let grid_x = self.ps1_snap_grid[0].clamp(16, 4096) as f32;
        let grid_y = self.ps1_snap_grid[1].clamp(16, 4096) as f32;
        let dither_strength = sanitize_f32(self.dither_strength, 1.0, 0.0, 2.0);
        let color_steps = f32::from(self.color_quantize_steps.max(2));
        let outline_thresh = sanitize_f32(self.outline_depth_threshold, 0.002, 0.0001, 0.5);
        let outline_r = sanitize_f32(self.outline_color[0], 0.04, 0.0, 1.0);
        let outline_g = sanitize_f32(self.outline_color[1], 0.04, 0.0, 1.0);
        let outline_b = sanitize_f32(self.outline_color[2], 0.06, 0.0, 1.0);

        GpuRetroUniform {
            snap_and_shading: [
                if self.ps1_vertex_snap { 1.0 } else { 0.0 },
                grid_x,
                grid_y,
                self.shading_mode.as_f32(),
            ],
            dither_and_outline: [
                if self.bayer_dither { 1.0 } else { 0.0 },
                dither_strength,
                color_steps,
                if self.outlines { 1.0 } else { 0.0 },
            ],
            outline_color_and_thresh: [outline_r, outline_g, outline_b, outline_thresh],
            clut_and_viewport: [
                clut_dims[0].max(1) as f32,
                clut_dims[1].max(1) as f32,
                internal_dims[0].max(1) as f32,
                internal_dims[1].max(1) as f32,
            ],
        }
    }

    /// Deterministic `blake3` digest of this retro configuration for `0 Hz` idle frame signatures.
    pub fn content_hash(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(&[
            u8::from(self.ps1_vertex_snap),
            self.shading_mode as u8,
            u8::from(self.bayer_dither),
            self.color_quantize_steps,
            u8::from(self.outlines),
            self.low_res_mode as u8,
        ]);
        h.update(&self.ps1_snap_grid[0].to_le_bytes());
        h.update(&self.ps1_snap_grid[1].to_le_bytes());
        for v in [
            self.dither_strength,
            self.outline_depth_threshold,
            self.outline_color[0],
            self.outline_color[1],
            self.outline_color[2],
        ] {
            h.update(&canonical_f32_bits(v).to_le_bytes());
        }
        *h.finalize().as_bytes()
    }
}

/// GPU-ready 64-byte `std140`-compatible uniform buffer for the Retro Stylization Suite.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct GpuRetroUniform {
    /// `[ps1_snap_enabled, snap_grid_x, snap_grid_y, shading_mode]`
    pub snap_and_shading: [f32; 4],
    /// `[bayer_dither_enabled, dither_strength, color_quantize_steps, outlines_enabled]`
    pub dither_and_outline: [f32; 4],
    /// `[outline_r, outline_g, outline_b, outline_depth_threshold]`
    pub outline_color_and_thresh: [f32; 4],
    /// `[clut_width, clut_height, internal_width, internal_height]`
    pub clut_and_viewport: [f32; 4],
}

const _: () = {
    assert!(core::mem::size_of::<GpuRetroUniform>() == 64);
};

#[inline]
fn sanitize_f32(v: f32, default: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        default
    }
}

#[inline]
fn canonical_f32_bits(v: f32) -> u32 {
    if v.is_nan() {
        0x7FC0_0000
    } else if v == 0.0 {
        0
    } else {
        v.to_bits()
    }
}
