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
        }
    }
}

impl std::error::Error for RenderError {}
