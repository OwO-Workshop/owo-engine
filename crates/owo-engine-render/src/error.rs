//! Error types for the `owo-engine-render` crate.

use core::fmt;

/// Error returned by renderer initialization, buffer packing, or frame submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    /// No compatible `wgpu` GPU adapter was found.
    NoAdapter,
    /// `wgpu::Adapter::request_device` failed.
    RequestDevice(String),
    /// Surface configuration or acquisition failed.
    SurfaceError(String),
    /// Mega-Buffer exceeded its configured vertex or index capacity.
    MegaBufferFull {
        requested_vertex_bytes: usize,
        available_vertex_bytes: usize,
        requested_indices: usize,
        available_indices: usize,
    },
    /// Draw call referenced a [`crate::MeshHandle`] not registered in the Mega-Buffer.
    InvalidMeshHandle(u32),
    /// Quantization scale must be strictly positive and finite.
    InvalidQuantScale,
    /// Palette byte slice did not match the exact 256 x RGBA8 (`1024` bytes) contract.
    PaletteLengthMismatch { expected: usize, actual: usize },
    /// GPU validation error caught via `wgpu::ErrorFilter::Validation`.
    GpuValidation(String),
    /// Offscreen RGBA8 readback failed.
    ReadbackFailed(String),
    /// WESL shader module composition or syntax error.
    ShaderCompile(String),
    /// Atomic shader hot-reload failed GPU validation (prior pipeline preserved).
    ShaderHotReload(String),
    /// CLUT texture violated power-of-two, `<= 128x128`, 4/8-bit, or `Nearest` constraints.
    InvalidClutTexture(String),
    /// Requested capture dimensions were zero or exceeded the safe texture dimension ceiling.
    InvalidCaptureDimensions {
        width: u32,
        height: u32,
        max_dim: u32,
    },
    /// RGBA8 pixel buffer length did not equal `width * height * 4`.
    ImageBufferLengthMismatch { expected: usize, actual: usize },
    /// Reference and actual images had different dimensions during visual comparison.
    ImageDimensionMismatch {
        expected: [u32; 2],
        actual: [u32; 2],
    },
    /// SSIM threshold was non-finite or outside `(0.0, 1.0]`.
    InvalidSsimThreshold(String),
    /// PNG encoding or decoding failed.
    PngCodec(String),
    /// Scene identifier contained unsafe path characters (`..`, `/`, `\`, NUL, or empty).
    InvalidSceneId(String),
    /// Filesystem write failed while saving a visual diff bundle.
    IoError(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter => write!(f, "no compatible wgpu GPU adapter found"),
            Self::RequestDevice(msg) => write!(f, "failed to request wgpu device: {msg}"),
            Self::SurfaceError(msg) => write!(f, "surface error: {msg}"),
            Self::MegaBufferFull {
                requested_vertex_bytes,
                available_vertex_bytes,
                requested_indices,
                available_indices,
            } => write!(
                f,
                "mega-buffer full (need {requested_vertex_bytes}B verts / {requested_indices} indices; have {available_vertex_bytes}B / {available_indices})"
            ),
            Self::InvalidMeshHandle(id) => write!(f, "invalid mesh handle {id}"),
            Self::InvalidQuantScale => {
                write!(f, "quantization scale must be finite and strictly positive")
            }
            Self::PaletteLengthMismatch { expected, actual } => {
                write!(
                    f,
                    "palette length mismatch: expected {expected} bytes, got {actual}"
                )
            }
            Self::GpuValidation(msg) => write!(f, "wgpu validation error: {msg}"),
            Self::ReadbackFailed(msg) => write!(f, "offscreen readback failed: {msg}"),
            Self::ShaderCompile(msg) => write!(f, "wesl shader compile error: {msg}"),
            Self::ShaderHotReload(msg) => {
                write!(
                    f,
                    "shader hot-reload rejected (prior pipeline active): {msg}"
                )
            }
            Self::InvalidClutTexture(msg) => write!(f, "invalid CLUT texture: {msg}"),
            Self::InvalidCaptureDimensions {
                width,
                height,
                max_dim,
            } => write!(
                f,
                "invalid capture dimensions {width}x{height} (expected 1..={max_dim})"
            ),
            Self::ImageBufferLengthMismatch { expected, actual } => write!(
                f,
                "RGBA8 image buffer length mismatch: expected {expected} bytes, got {actual}"
            ),
            Self::ImageDimensionMismatch { expected, actual } => write!(
                f,
                "image dimension mismatch: expected {}x{}, got {}x{}",
                expected[0], expected[1], actual[0], actual[1]
            ),
            Self::InvalidSsimThreshold(msg) => write!(f, "invalid SSIM threshold: {msg}"),
            Self::PngCodec(msg) => write!(f, "PNG codec error: {msg}"),
            Self::InvalidSceneId(msg) => write!(f, "invalid scene_id: {msg}"),
            Self::IoError(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for RenderError {}
