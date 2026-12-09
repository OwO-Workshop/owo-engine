//! Indexed 4-bit (16-color) and 8-bit (256-color) CLUT texture support (`Nearest` sampling only).
//!
//! Enforces `.owo-spec/products/owo-engine.md` budgets: power-of-two dimensions hard-capped
//! at `128x128`, indexed 4-bit or 8-bit palette entries, zero 4K PBR maps, and exact nearest
//! texel lookup via `R8Uint` + `textureLoad`.

use owo_engine_asset::RenderTextureDesc;

use crate::error::RenderError;

/// Maximum permitted CLUT texture dimension (`128x128` px per `.owo-spec/products/owo-engine.md`).
pub const MAX_CLUT_TEXTURE_DIM: u32 = 128;

/// Bit 0 of [`crate::PackedVertex12::flags`]: sample color index from the bound CLUT texture
/// using vertex UV instead of the per-vertex `palette_idx`.
pub const VERTEX_FLAG_USE_CLUT: u8 = 1 << 0;

/// Supported CLUT bit depths (`4`-bit = 16 colors, `8`-bit = 256 colors).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ClutBitDepth {
    Bits4 = 4,
    Bits8 = 8,
}

/// Validated indexed CLUT texture ready for `wgpu::TextureFormat::R8Uint` upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClutTexture {
    width: u32,
    height: u32,
    bit_depth: ClutBitDepth,
    /// Unpacked `width * height` palette indices (`0..16` for 4-bit, `0..256` for 8-bit).
    indices: Vec<u8>,
}

impl ClutTexture {
    /// Default 1x1 sentinel CLUT texture (index `0`) bound when no game CLUT texture is active.
    pub fn default_1x1() -> Self {
        Self {
            width: 1,
            height: 1,
            bit_depth: ClutBitDepth::Bits8,
            indices: vec![0],
        }
    }

    /// Construct a validated CLUT texture from unpacked palette indices (`width * height` bytes).
    ///
    /// For [`ClutBitDepth::Bits4`], every index must be `< 16`.
    pub fn from_indices(
        width: u32,
        height: u32,
        bit_depth: ClutBitDepth,
        indices: Vec<u8>,
    ) -> Result<Self, RenderError> {
        validate_dimensions(width, height)?;
        let expected = (width as usize) * (height as usize);
        if indices.len() != expected {
            return Err(RenderError::InvalidClutTexture(format!(
                "index byte length {} does not match {}x{} ({expected})",
                indices.len(),
                width,
                height
            )));
        }
        if matches!(bit_depth, ClutBitDepth::Bits4)
            && let Some((pos, &val)) = indices.iter().enumerate().find(|(_, v)| **v >= 16)
        {
            return Err(RenderError::InvalidClutTexture(format!(
                "4-bit CLUT index {val} at pixel {pos} exceeds 15"
            )));
        }
        Ok(Self {
            width,
            height,
            bit_depth,
            indices,
        })
    }

    /// Decode a packed 4-bit (`i0 | (i1 << 4)`) or 8-bit CLUT texture from an `.lpak`
    /// [`RenderTextureDesc`] and its accompanying `texture_blob`.
    ///
    /// Decodes the indexed pixel payload (`pixel_offset..pixel_len`); callers bind the
    /// matching 256-entry palette via [`crate::CoreRenderer::set_palette`].
    pub fn from_lpak_texture(
        desc: &RenderTextureDesc,
        texture_blob: &[u8],
    ) -> Result<Self, RenderError> {
        let width = u32::from(desc.width);
        let height = u32::from(desc.height);
        validate_dimensions(width, height)?;
        if desc.filter != 0 {
            return Err(RenderError::InvalidClutTexture(format!(
                "CLUT texture filter {} is unsupported (only Nearest=0 is allowed)",
                desc.filter
            )));
        }
        let bit_depth = match desc.clut_bits {
            4 => ClutBitDepth::Bits4,
            8 => ClutBitDepth::Bits8,
            other => {
                return Err(RenderError::InvalidClutTexture(format!(
                    "unsupported CLUT bit depth {other} (expected 4 or 8)"
                )));
            }
        };
        let pixel_start = desc.pixel_offset as usize;
        let pixel_len = desc.pixel_len as usize;
        let pixel_end = pixel_start
            .checked_add(pixel_len)
            .ok_or_else(|| RenderError::InvalidClutTexture("pixel range overflow".into()))?;
        let packed = texture_blob.get(pixel_start..pixel_end).ok_or_else(|| {
            RenderError::InvalidClutTexture(format!(
                "pixel slice {pixel_start}..{pixel_end} out of bounds for blob len {}",
                texture_blob.len()
            ))
        })?;

        let pixel_count = (width as usize) * (height as usize);
        let indices = match bit_depth {
            ClutBitDepth::Bits8 => {
                if packed.len() != pixel_count {
                    return Err(RenderError::InvalidClutTexture(format!(
                        "8-bit CLUT pixel_len {} != {pixel_count}",
                        packed.len()
                    )));
                }
                packed.to_vec()
            }
            ClutBitDepth::Bits4 => {
                let expected_packed = pixel_count.div_ceil(2);
                if packed.len() != expected_packed {
                    return Err(RenderError::InvalidClutTexture(format!(
                        "4-bit CLUT pixel_len {} != {expected_packed}",
                        packed.len()
                    )));
                }
                let mut out = Vec::with_capacity(pixel_count);
                for &byte in packed {
                    out.push(byte & 0x0F);
                    if out.len() < pixel_count {
                        out.push((byte >> 4) & 0x0F);
                    }
                }
                out
            }
        };

        Ok(Self {
            width,
            height,
            bit_depth,
            indices,
        })
    }

    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub const fn bit_depth(&self) -> ClutBitDepth {
        self.bit_depth
    }

    #[inline]
    pub fn indices(&self) -> &[u8] {
        &self.indices
    }

    /// Sample the CLUT index at `(x, y)` using clamped nearest coordinates (matches WGSL `textureLoad`).
    #[inline]
    pub fn sample_nearest(&self, u: f32, v: f32) -> u8 {
        let u = if u.is_finite() {
            u.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let v = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let tx = ((u * self.width as f32).floor() as u32).min(self.width - 1);
        let ty = ((v * self.height as f32).floor() as u32).min(self.height - 1);
        self.indices[(ty * self.width + tx) as usize]
    }

    /// Deterministic `blake3` content hash of dimensions, bit depth, and indices.
    pub fn content_hash(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(&self.width.to_le_bytes());
        h.update(&self.height.to_le_bytes());
        h.update(&[self.bit_depth as u8]);
        h.update(&self.indices);
        *h.finalize().as_bytes()
    }
}

fn validate_dimensions(width: u32, height: u32) -> Result<(), RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidClutTexture(
            "CLUT texture width and height must be non-zero".into(),
        ));
    }
    if width > MAX_CLUT_TEXTURE_DIM || height > MAX_CLUT_TEXTURE_DIM {
        return Err(RenderError::InvalidClutTexture(format!(
            "CLUT texture {width}x{height} exceeds {MAX_CLUT_TEXTURE_DIM}x{MAX_CLUT_TEXTURE_DIM} cap"
        )));
    }
    if !width.is_power_of_two() || !height.is_power_of_two() {
        return Err(RenderError::InvalidClutTexture(format!(
            "CLUT texture {width}x{height} must have power-of-two dimensions"
        )));
    }
    Ok(())
}
