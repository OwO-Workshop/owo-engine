//! Native 120 Hz Metal presentation configuration and deterministic `0 Hz` idle frame gating.
//!
//! When the scene signature (camera pose, viewport, light, palette, mega-buffer generation,
//! and draw instances) is unchanged from the previous frame, the renderer skips GPU
//! submission entirely (`0 Hz` idle), saving battery and thermal headroom on Apple Silicon.

use crate::rebase::CameraState;
use crate::renderer::DrawInstance;
use crate::shadow::DirectionalLight;

/// Native Apple Silicon ProMotion presentation target (`120 Hz`).
pub const TARGET_METAL_REFRESH_HZ: u32 = 120;

/// Presentation policy for surface configuration and `0 Hz` idle skipping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentationConfig {
    /// Target refresh rate in Hz (`120` on Apple Silicon Metal).
    pub target_refresh_hz: u32,
    /// When `true`, static frames with identical [`FrameSignature`] skip GPU work (`0 Hz` idle).
    pub enable_idle_skip: bool,
    /// Maximum frames in flight queued on the swapchain (`2` for smooth 120 Hz Metal pacing).
    pub desired_maximum_frame_latency: u32,
}

impl Default for PresentationConfig {
    fn default() -> Self {
        Self {
            target_refresh_hz: TARGET_METAL_REFRESH_HZ,
            enable_idle_skip: true,
            desired_maximum_frame_latency: 2,
        }
    }
}

/// Select the optimal `wgpu::PresentMode` for 120 Hz tear-free Metal / WebGPU presentation.
pub fn select_present_mode(available: &[wgpu::PresentMode]) -> wgpu::PresentMode {
    // On Apple Silicon Metal (CAMetalLayer), `Fifo` locks cleanly to native 120 Hz ProMotion
    // without tearing; prefer `Fifo` -> `AutoVsync` -> `Mailbox` -> first available.
    for preferred in [
        wgpu::PresentMode::Fifo,
        wgpu::PresentMode::AutoVsync,
        wgpu::PresentMode::Mailbox,
    ] {
        if available.contains(&preferred) {
            return preferred;
        }
    }
    available
        .first()
        .copied()
        .unwrap_or(wgpu::PresentMode::Fifo)
}

/// Build a `wgpu::SurfaceConfiguration` configured for 120 Hz Metal / WebGPU presentation.
///
/// Prefers `preferred_format` when supported by `caps`, falling back to sRGB or the first
/// advertised format. Returns `None` if `width == 0 || height == 0`.
pub fn build_surface_config(
    caps: &wgpu::SurfaceCapabilities,
    width: u32,
    height: u32,
    config: PresentationConfig,
    preferred_format: Option<wgpu::TextureFormat>,
) -> Option<wgpu::SurfaceConfiguration> {
    if width == 0 || height == 0 {
        return None;
    }
    let format = preferred_format
        .filter(|pf| caps.formats.contains(pf))
        .or_else(|| {
            caps.formats.iter().copied().find(|f| {
                matches!(
                    f,
                    wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
                )
            })
        })
        .or_else(|| caps.formats.first().copied())
        .unwrap_or(wgpu::TextureFormat::Bgra8UnormSrgb);
    let alpha_mode = caps
        .alpha_modes
        .first()
        .copied()
        .unwrap_or(wgpu::CompositeAlphaMode::Auto);
    Some(wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: wgpu::SurfaceColorSpace::Srgb,
        width,
        height,
        present_mode: select_present_mode(&caps.present_modes),
        desired_maximum_frame_latency: config.desired_maximum_frame_latency.clamp(1, 3),
        alpha_mode,
        view_formats: vec![],
    })
}

/// Deterministic `blake3` digest of all visual inputs to a frame for `0 Hz` idle detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameSignature(pub [u8; 32]);

/// Tracks the last rendered [`FrameSignature`] to enforce `0 Hz` idle when static.
#[derive(Clone, Debug, Default)]
pub struct IdleTracker {
    last_rendered: Option<FrameSignature>,
    force_next: bool,
    skipped_frames: u64,
    rendered_frames: u64,
}

impl IdleTracker {
    /// Create a fresh idle tracker.
    pub const fn new() -> Self {
        Self {
            last_rendered: None,
            force_next: true,
            skipped_frames: 0,
            rendered_frames: 0,
        }
    }

    /// Force the next frame to render even if the signature matches (e.g. after surface resize).
    #[inline]
    pub fn mark_dirty(&mut self) {
        self.force_next = true;
    }

    /// Return `true` if the frame must be rendered, or `false` if it can be skipped (`0 Hz` idle).
    #[inline]
    pub fn should_render(&self, sig: FrameSignature, enable_idle_skip: bool) -> bool {
        if !enable_idle_skip || self.force_next {
            return true;
        }
        self.last_rendered != Some(sig)
    }

    /// Record that `sig` was rendered to the GPU.
    #[inline]
    pub fn record_rendered(&mut self, sig: FrameSignature) {
        self.last_rendered = Some(sig);
        self.force_next = false;
        self.rendered_frames = self.rendered_frames.saturating_add(1);
    }

    /// Record that a frame was skipped due to `0 Hz` idle.
    #[inline]
    pub fn record_skipped(&mut self) {
        self.skipped_frames = self.skipped_frames.saturating_add(1);
    }

    /// Total frames submitted to the GPU.
    #[inline]
    pub const fn rendered_frames(&self) -> u64 {
        self.rendered_frames
    }

    /// Total frames skipped due to `0 Hz` idle.
    #[inline]
    pub const fn skipped_frames(&self) -> u64 {
        self.skipped_frames
    }
}

/// Canonicalize `f32` bits for hashing (`-0.0 -> +0.0`, NaN -> canonical quiet NaN).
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

/// Hash a camera, light, clear color, palette hash, mega-buffer generation, and draw instances
/// without heap allocation so 120 Hz idle checks stay zero-allocation.
pub fn compute_frame_signature(
    camera: &CameraState,
    light: &DirectionalLight,
    clear_color: [f32; 4],
    palette_hash: &[u8; 32],
    mega_generation: u64,
    instances: &[DrawInstance],
) -> FrameSignature {
    compute_frame_signature_with_state(
        camera,
        light,
        clear_color,
        palette_hash,
        mega_generation,
        &[0u8; 32],
        &[0u8; 32],
        0,
        instances,
    )
}

/// Extended zero-allocation frame signature including retro stylization, CLUT texture, and shader generation.
#[allow(clippy::too_many_arguments)]
pub fn compute_frame_signature_with_state(
    camera: &CameraState,
    light: &DirectionalLight,
    clear_color: [f32; 4],
    palette_hash: &[u8; 32],
    mega_generation: u64,
    retro_hash: &[u8; 32],
    clut_hash: &[u8; 32],
    shader_generation: u64,
    instances: &[DrawInstance],
) -> FrameSignature {
    let mut h = blake3::Hasher::new();
    // Camera
    h.update(&camera.world_pos.x.to_bits().to_le_bytes());
    h.update(&camera.world_pos.y.to_bits().to_le_bytes());
    h.update(&camera.world_pos.z.to_bits().to_le_bytes());
    h.update(&camera.rotation.x().to_bits().to_le_bytes());
    h.update(&camera.rotation.y().to_bits().to_le_bytes());
    h.update(&camera.rotation.z().to_bits().to_le_bytes());
    h.update(&camera.rotation.w().to_bits().to_le_bytes());
    h.update(&canonical_f32_bits(camera.fov_y_rad).to_le_bytes());
    h.update(&canonical_f32_bits(camera.near).to_le_bytes());
    h.update(&canonical_f32_bits(camera.far).to_le_bytes());
    h.update(&camera.viewport[0].to_le_bytes());
    h.update(&camera.viewport[1].to_le_bytes());

    // Light + clear color
    for v in light
        .direction
        .into_iter()
        .chain(light.color)
        .chain([
            light.intensity,
            light.ambient,
            light.shadow_half_extent,
            light.shadow_depth,
            light.shadow_bias,
        ])
        .chain(clear_color)
    {
        h.update(&canonical_f32_bits(v).to_le_bytes());
    }

    // Palette + MegaBuffer generation + Retro/CLUT/Shader state
    h.update(palette_hash);
    h.update(&mega_generation.to_le_bytes());
    h.update(retro_hash);
    h.update(clut_hash);
    h.update(&shader_generation.to_le_bytes());

    // Instances
    h.update(&(instances.len() as u64).to_le_bytes());
    for inst in instances {
        h.update(&inst.mesh.0.to_le_bytes());
        h.update(&inst.world_pos.x.to_bits().to_le_bytes());
        h.update(&inst.world_pos.y.to_bits().to_le_bytes());
        h.update(&inst.world_pos.z.to_bits().to_le_bytes());
        h.update(&inst.rotation.x().to_bits().to_le_bytes());
        h.update(&inst.rotation.y().to_bits().to_le_bytes());
        h.update(&inst.rotation.z().to_bits().to_le_bytes());
        h.update(&inst.rotation.w().to_bits().to_le_bytes());
        for s in inst.scale {
            h.update(&canonical_f32_bits(s).to_le_bytes());
        }
        h.update(&[inst.palette_offset]);
    }

    FrameSignature(*h.finalize().as_bytes())
}
