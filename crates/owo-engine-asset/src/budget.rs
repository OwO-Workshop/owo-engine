//! PS1/N64 "Limit the Canvas" hardware and asset budgets enforced at bake time.

use owo_engine_math::Fixed;

use crate::error::BakeError;

/// Default hard local coordinate ceiling (`|coord| <= 16384`).
pub const DEFAULT_MAX_LOCAL_COORD: i32 = 16_384;
/// Default hero mesh triangle ceiling (`<= 3,000` tris; spec range `1,500..=3,000`).
pub const DEFAULT_MAX_HERO_TRIS: u32 = 3_000;
/// Default prop/modular-kit triangle ceiling (`<= 400` tris; spec range `100..=400`).
pub const DEFAULT_MAX_PROP_TRIS: u32 = 400;
/// Default on-screen scene triangle ceiling (`<= 30,000` tris; spec range `15,000..=30,000`).
pub const DEFAULT_MAX_SCENE_TRIS: u32 = 30_000;
/// Default max texture edge in pixels (`64` or `128`, power of two only).
pub const DEFAULT_MAX_TEXTURE_DIM: u16 = 128;
/// Default max texture VRAM per streaming chunk (`4 MiB`).
pub const DEFAULT_MAX_CHUNK_VRAM_BYTES: u32 = 4 * 1024 * 1024;
/// Default max `core.lpak` byte budget (`2 MiB`).
pub const DEFAULT_MAX_CORE_PACK_BYTES: u64 = 2 * 1024 * 1024;

/// Asset class determining per-mesh triangle budget.
#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MeshClass {
    Prop = 0,
    Hero = 1,
    Terrain = 2,
}

impl MeshClass {
    #[inline]
    pub const fn to_u16(self) -> u16 {
        self as u16
    }

    #[inline]
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            0 => Some(Self::Prop),
            1 => Some(Self::Hero),
            2 => Some(Self::Terrain),
            _ => None,
        }
    }
}

/// Texture filtering mode; only [`TextureFilter::Nearest`] passes the PS1/N64 gate.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureFilter {
    Nearest = 0,
    Linear = 1,
}

/// Forbidden 4K PBR material channels rejected at bake time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PbrChannel {
    NormalMap,
    MetallicRoughnessMap,
    OcclusionMap,
    EmissiveMap,
}

/// Configurable PS1/N64 "Limit the Canvas" bake-time ceilings (per title in `game.toml`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BakeBudgets {
    pub max_hero_tris: u32,
    pub max_prop_tris: u32,
    pub max_scene_tris: u32,
    pub max_texture_dim: u16,
    pub max_chunk_vram_bytes: u32,
    pub max_core_pack_bytes: u64,
    pub max_local_coord: i32,
}

impl Default for BakeBudgets {
    fn default() -> Self {
        Self {
            max_hero_tris: DEFAULT_MAX_HERO_TRIS,
            max_prop_tris: DEFAULT_MAX_PROP_TRIS,
            max_scene_tris: DEFAULT_MAX_SCENE_TRIS,
            max_texture_dim: DEFAULT_MAX_TEXTURE_DIM,
            max_chunk_vram_bytes: DEFAULT_MAX_CHUNK_VRAM_BYTES,
            max_core_pack_bytes: DEFAULT_MAX_CORE_PACK_BYTES,
            max_local_coord: DEFAULT_MAX_LOCAL_COORD,
        }
    }
}

impl BakeBudgets {
    /// Strict lower-end PS1/N64 preset (`1,500` hero / `100` prop / `15,000` scene / `64x64` tex / `1 MiB` core).
    pub const fn strict() -> Self {
        Self {
            max_hero_tris: 1_500,
            max_prop_tris: 100,
            max_scene_tris: 15_000,
            max_texture_dim: 64,
            max_chunk_vram_bytes: 2 * 1024 * 1024,
            max_core_pack_bytes: 1024 * 1024,
            max_local_coord: DEFAULT_MAX_LOCAL_COORD,
        }
    }

    /// Return the per-mesh triangle ceiling for `class`.
    #[inline]
    pub const fn max_tris_for(&self, class: MeshClass) -> u32 {
        match class {
            MeshClass::Prop => self.max_prop_tris,
            MeshClass::Hero => self.max_hero_tris,
            MeshClass::Terrain => self.max_scene_tris,
        }
    }

    /// Enforce per-mesh triangle budget.
    pub fn validate_mesh_tris(
        &self,
        name: &str,
        class: MeshClass,
        tris: u32,
    ) -> Result<(), BakeError> {
        let max_tris = self.max_tris_for(class);
        if tris > max_tris {
            return Err(BakeError::MeshTriBudgetExceeded {
                name: name.to_owned(),
                class,
                tris,
                max_tris,
            });
        }
        Ok(())
    }

    /// Enforce total visible scene triangle budget.
    pub fn validate_scene_tris(&self, tris: u32) -> Result<(), BakeError> {
        if tris > self.max_scene_tris {
            return Err(BakeError::SceneTriBudgetExceeded {
                tris,
                max_tris: self.max_scene_tris,
            });
        }
        Ok(())
    }

    /// Enforce power-of-two, max dimension (`64x64`/`128x128`), 4/8-bit CLUT, and `Nearest` filter.
    pub fn validate_texture(
        &self,
        name: &str,
        width: u32,
        height: u32,
        clut_bits: u8,
        filter: TextureFilter,
    ) -> Result<(), BakeError> {
        if width == 0 || height == 0 || !width.is_power_of_two() || !height.is_power_of_two() {
            return Err(BakeError::TextureNonPowerOfTwo {
                name: name.to_owned(),
                width,
                height,
            });
        }
        let max_dim = u32::from(self.max_texture_dim);
        if width > max_dim || height > max_dim {
            return Err(BakeError::TextureTooLarge {
                name: name.to_owned(),
                width,
                height,
                max_dim: self.max_texture_dim,
            });
        }
        if clut_bits != 4 && clut_bits != 8 {
            return Err(BakeError::TextureInvalidClutBits {
                name: name.to_owned(),
                bits: clut_bits,
            });
        }
        if filter != TextureFilter::Nearest {
            return Err(BakeError::TextureFilterNotNearest {
                name: name.to_owned(),
            });
        }
        Ok(())
    }

    /// Enforce hard local coordinate gate `|coord| <= max_local_coord` on fixed-point `I16F16` bits.
    ///
    /// Also rejects budgets configured above the wire-format ceiling [`DEFAULT_MAX_LOCAL_COORD`].
    pub fn validate_fixed_coord(&self, name: &str, axis: char, v: Fixed) -> Result<(), BakeError> {
        if self.max_local_coord <= 0 || self.max_local_coord > DEFAULT_MAX_LOCAL_COORD {
            return Err(BakeError::CoordOutOfRange {
                name: name.to_owned(),
                axis,
                limit: DEFAULT_MAX_LOCAL_COORD,
            });
        }
        let limit_bits = i64::from(self.max_local_coord) << 16;
        let bits = i64::from(v.to_bits());
        if bits < -limit_bits || bits > limit_bits {
            return Err(BakeError::CoordOutOfRange {
                name: name.to_owned(),
                axis,
                limit: self.max_local_coord,
            });
        }
        Ok(())
    }

    /// Enforce `core.lpak` byte size ceiling (`<= 2 MiB` default).
    pub fn validate_core_size(&self, size: u64) -> Result<(), BakeError> {
        if size > self.max_core_pack_bytes {
            return Err(BakeError::CorePackTooLarge {
                size,
                max_size: self.max_core_pack_bytes,
            });
        }
        Ok(())
    }

    /// Enforce per-chunk texture VRAM ceiling.
    pub fn validate_chunk_vram(&self, chunk: &str, bytes: u32) -> Result<(), BakeError> {
        if bytes > self.max_chunk_vram_bytes {
            return Err(BakeError::ChunkVramExceeded {
                chunk: chunk.to_owned(),
                bytes,
                max_bytes: self.max_chunk_vram_bytes,
            });
        }
        Ok(())
    }
}

/// Check whether a raw `I16F16` value lies within `[-DEFAULT_MAX_LOCAL_COORD, DEFAULT_MAX_LOCAL_COORD]`.
#[inline]
pub const fn is_valid_local_coord_bits(bits: i32) -> bool {
    let limit = (DEFAULT_MAX_LOCAL_COORD as i64) << 16;
    let v = bits as i64;
    v >= -limit && v <= limit
}
