//! Headless `wgpu` offscreen `viewport_capture` (`compatible_surface: None`)
//! supporting Apple Silicon Metal and Linux Mesa Lavapipe software fallback.

use crate::error::RenderError;
use crate::png::{decode_rgba8_png, encode_rgba8_png};
use crate::renderer::FrameStats;
#[cfg(not(target_arch = "wasm32"))]
use crate::renderer::{CoreRenderer, SceneFrame};

/// Maximum supported width or height (in pixels) for offscreen viewport captures and PNG images.
pub const MAX_CAPTURE_DIM: u32 = 4096;

/// Preferred backend selection for headless `wgpu` initialization (`compatible_surface: None`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeadlessBackend {
    /// Prefer native hardware GPU (Apple Silicon Metal / Vulkan), automatically falling back
    /// to a software adapter (Linux Mesa Lavapipe) when no hardware GPU is available.
    #[default]
    Auto,
    /// Restrict adapter discovery to Apple Metal (`wgpu::Backends::METAL`).
    Metal,
    /// Restrict adapter discovery to Vulkan (`wgpu::Backends::VULKAN`), falling back to
    /// software Vulkan (Mesa Lavapipe) if no hardware Vulkan GPU is present.
    Vulkan,
    /// Force software fallback adapter selection (`force_fallback_adapter: true`, e.g., Lavapipe).
    Fallback,
}

impl HeadlessBackend {
    /// Return the `wgpu::Backends` mask for this backend preference.
    #[must_use]
    pub const fn wgpu_backends(self) -> wgpu::Backends {
        match self {
            Self::Auto | Self::Fallback => wgpu::Backends::all(),
            Self::Metal => wgpu::Backends::METAL,
            Self::Vulkan => wgpu::Backends::VULKAN,
        }
    }
}

/// Validated tightly-packed RGBA8 image (`width * height * 4` bytes, `1..=MAX_CAPTURE_DIM`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl RgbaImage {
    /// Construct a validated RGBA8 image from a tightly packed pixel buffer.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, RenderError> {
        if width == 0 || height == 0 || width > MAX_CAPTURE_DIM || height > MAX_CAPTURE_DIM {
            return Err(RenderError::InvalidCaptureDimensions {
                width,
                height,
                max_dim: MAX_CAPTURE_DIM,
            });
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or(RenderError::InvalidCaptureDimensions {
                width,
                height,
                max_dim: MAX_CAPTURE_DIM,
            })?;
        if rgba.len() != expected {
            return Err(RenderError::ImageBufferLengthMismatch {
                expected,
                actual: rgba.len(),
            });
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// Create a solid-color RGBA8 image of `width x height`.
    pub fn solid(width: u32, height: u32, color: [u8; 4]) -> Result<Self, RenderError> {
        if width == 0 || height == 0 || width > MAX_CAPTURE_DIM || height > MAX_CAPTURE_DIM {
            return Err(RenderError::InvalidCaptureDimensions {
                width,
                height,
                max_dim: MAX_CAPTURE_DIM,
            });
        }
        let pixel_count = (width as usize) * (height as usize);
        let mut rgba = Vec::with_capacity(pixel_count * 4);
        for _ in 0..pixel_count {
            rgba.extend_from_slice(&color);
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    #[inline]
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.rgba
    }

    #[inline]
    #[must_use]
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.rgba
    }

    /// Read the RGBA8 pixel at `(x, y)`, returning `None` if out of bounds.
    #[inline]
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Some([
            self.rgba[idx],
            self.rgba[idx + 1],
            self.rgba[idx + 2],
            self.rgba[idx + 3],
        ])
    }

    /// Set the RGBA8 pixel at `(x, y)`, returning `false` if out of bounds.
    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) -> bool {
        if x >= self.width || y >= self.height {
            return false;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        self.rgba[idx..idx + 4].copy_from_slice(&rgba);
        true
    }

    /// Encode this image as a lossless RGBA8 PNG.
    pub fn encode_png(&self) -> Result<Vec<u8>, RenderError> {
        encode_rgba8_png(self.width, self.height, &self.rgba)
    }

    /// Decode an RGBA8 PNG emitted by [`Self::encode_png`] (or compatible stored-DEFLATE PNG).
    pub fn decode_png(bytes: &[u8]) -> Result<Self, RenderError> {
        decode_rgba8_png(bytes)
    }
}

/// Output of a headless offscreen `viewport_capture`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewportCaptureResult {
    /// Captured RGBA8 frame pixels.
    pub image: RgbaImage,
    /// Per-frame GPU telemetry.
    pub stats: FrameStats,
    /// Active `wgpu` backend (e.g. `Metal` on macOS, `Vulkan` on Linux Lavapipe).
    pub adapter_backend: wgpu::Backend,
    /// Human-readable GPU/software adapter name.
    pub adapter_name: String,
}

/// Capture an offscreen viewport frame (`compatible_surface: None`) on native Metal or Lavapipe.
#[cfg(not(target_arch = "wasm32"))]
pub fn viewport_capture(
    renderer: &mut CoreRenderer,
    frame: &SceneFrame<'_>,
) -> Result<ViewportCaptureResult, RenderError> {
    renderer.viewport_capture(frame)
}
