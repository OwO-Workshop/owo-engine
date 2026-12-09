//! 256-entry RGBA8 1D Palette LUT (`1024` bytes CPU / `4096` bytes GPU uniform).
//!
//! Indexing uses `u8` (`0..=255`), making out-of-bounds palette lookups unrepresentable.

use bytemuck::{Pod, Zeroable};
use owo_engine_asset::{DecodedPaletteSection, PALETTE_BYTES, PALETTE_ENTRIES};

use crate::error::RenderError;

/// Exact 256-entry RGBA8 Palette LUT matching `.lpak`'s `Palette` section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteLut {
    entries: [[u8; 4]; PALETTE_ENTRIES],
}

/// GPU-ready `std140`-compatible 256-entry linear RGBA `vec4<f32>` uniform buffer (`4096` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct GpuPaletteUniform {
    pub colors: [[f32; 4]; PALETTE_ENTRIES],
}

const _: () = {
    assert!(core::mem::size_of::<GpuPaletteUniform>() == PALETTE_ENTRIES * 16);
};

impl PaletteLut {
    /// Construct a Palette LUT from an exact 256-entry RGBA8 array.
    #[inline]
    pub const fn new(entries: [[u8; 4]; PALETTE_ENTRIES]) -> Self {
        Self { entries }
    }

    /// Parse a Palette LUT from a raw `1024`-byte RGBA8 slice.
    pub fn from_rgba_bytes(bytes: &[u8]) -> Result<Self, RenderError> {
        if bytes.len() != PALETTE_BYTES {
            return Err(RenderError::PaletteLengthMismatch {
                expected: PALETTE_BYTES,
                actual: bytes.len(),
            });
        }
        let mut entries = [[0u8; 4]; PALETTE_ENTRIES];
        for (dst, &chunk) in entries.iter_mut().zip(bytes.as_chunks::<4>().0.iter()) {
            *dst = chunk;
        }
        Ok(Self { entries })
    }

    /// Construct a Palette LUT from a decoded `.lpak` palette section.
    #[inline]
    pub const fn from_lpak_palette(section: &DecodedPaletteSection) -> Self {
        Self {
            entries: section.entries,
        }
    }

    /// Built-in 256-entry PS1/N64 retro palette (grayscales + 4-biome ramps + accents).
    pub fn default_retro() -> Self {
        let mut entries = [[0u8; 4]; PALETTE_ENTRIES];
        // 0..16: grayscale ramp
        for (i, slot) in entries.iter_mut().take(16).enumerate() {
            let v = ((i * 255) / 15) as u8;
            *slot = [v, v, v, 255];
        }
        // 16..232: 6x6x6 RGB color cube (216 colors)
        let mut idx = 16;
        for r in 0..6u8 {
            for g in 0..6u8 {
                for b in 0..6u8 {
                    entries[idx] = [r * 51, g * 51, b * 51, 255];
                    idx += 1;
                }
            }
        }
        // 232..256: 24 warm/cool biome accents (red-rock, sand, pine, snow/ice)
        let accents: [[u8; 4]; 24] = [
            [184, 78, 48, 255],   // red-rock
            [152, 62, 38, 255],   // dark canyon
            [214, 118, 72, 255],  // sunlit sandstone
            [120, 96, 84, 255],   // gravel
            [228, 198, 138, 255], // desert sand
            [242, 224, 178, 255], // bright dune
            [236, 236, 226, 255], // salt flat
            [196, 158, 96, 255],  // ochre
            [78, 56, 40, 255],    // deep mud
            [106, 78, 52, 255],   // dirt
            [132, 92, 54, 255],   // timber
            [42, 94, 48, 255],    // alpine pine
            [64, 128, 62, 255],   // moss
            [92, 152, 74, 255],   // meadow
            [232, 242, 250, 255], // glacier snow
            [168, 212, 238, 255], // glacier ice
            [112, 172, 214, 255], // deep ice
            [220, 44, 44, 255],   // SxS chassis red
            [244, 184, 28, 255],  // hazard yellow
            [44, 128, 224, 255],  // cobalt
            [238, 108, 36, 255],  // racing orange
            [36, 38, 44, 255],    // tire rubber
            [180, 188, 196, 255], // brushed alloy
            [255, 255, 255, 255], // pure white
        ];
        entries[232..256].copy_from_slice(&accents);
        Self { entries }
    }

    /// Look up the RGBA8 color at `index` (infallible: `u8` covers `0..=255`).
    #[inline]
    pub const fn get(&self, index: u8) -> [u8; 4] {
        self.entries[index as usize]
    }

    /// Look up the sRGB-to-linear `[f32; 4]` color at `index`.
    #[inline]
    pub fn get_linear_f32(&self, index: u8) -> [f32; 4] {
        rgba8_to_linear_f32(self.entries[index as usize])
    }

    /// Return all 256 RGBA8 entries.
    #[inline]
    pub const fn entries(&self) -> &[[u8; 4]; PALETTE_ENTRIES] {
        &self.entries
    }

    /// Find the nearest palette index to an RGBA8 color using squared Euclidean RGB distance.
    pub fn nearest_index(&self, rgba: [u8; 4]) -> u8 {
        let mut best_idx = 0u8;
        let mut best_dist = u32::MAX;
        for (i, entry) in self.entries.iter().enumerate() {
            let dr = i32::from(entry[0]) - i32::from(rgba[0]);
            let dg = i32::from(entry[1]) - i32::from(rgba[1]);
            let db = i32::from(entry[2]) - i32::from(rgba[2]);
            let dist = (dr * dr + dg * dg + db * db) as u32;
            if dist < best_dist {
                best_dist = dist;
                best_idx = i as u8;
                if dist == 0 {
                    break;
                }
            }
        }
        best_idx
    }

    /// Convert to GPU uniform payload (`4096` bytes, linear RGB + alpha).
    pub fn to_gpu_uniform(&self) -> GpuPaletteUniform {
        let mut colors = [[0.0f32; 4]; PALETTE_ENTRIES];
        for (dst, &src) in colors.iter_mut().zip(self.entries.iter()) {
            *dst = rgba8_to_linear_f32(src);
        }
        GpuPaletteUniform { colors }
    }

    /// Deterministic `blake3` content hash of the 256-entry palette.
    pub fn content_hash(&self) -> [u8; 32] {
        *blake3::hash(bytemuck::cast_slice(&self.entries)).as_bytes()
    }
}

impl Default for PaletteLut {
    #[inline]
    fn default() -> Self {
        Self::default_retro()
    }
}

#[inline]
fn srgb_u8_to_linear(c: u8) -> f32 {
    let s = c as f32 / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn rgba8_to_linear_f32(rgba: [u8; 4]) -> [f32; 4] {
    [
        srgb_u8_to_linear(rgba[0]),
        srgb_u8_to_linear(rgba[1]),
        srgb_u8_to_linear(rgba[2]),
        rgba[3] as f32 / 255.0,
    ]
}
