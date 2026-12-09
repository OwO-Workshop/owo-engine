//! Shared `#[repr(C)]` zero-padding POD binary schema for `.lpak` archives.
//!
//! Shared across native host baker (`aarch64-apple-darwin`, `x86_64-linux`) and
//! shipped browser runtime (`wasm32-unknown-unknown`) to prevent baker/runtime drift.

#[cfg(not(target_endian = "little"))]
compile_error!("owo-engine-asset .lpak wire format requires a little-endian target");

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{Fixed, FxAabb, FxVec3};
use owo_engine_sim::{SurfaceTag, Triangle};

use crate::budget::is_valid_local_coord_bits;
use crate::error::LpakError;

/// Canonical 4-byte `.lpak` magic header (`"LPAK"`).
pub const LPAK_MAGIC: [u8; 4] = *b"LPAK";
/// Canonical `.lpak` wire format version.
pub const LPAK_VERSION: u16 = 1;
/// Canonical `SIM` section schema version.
pub const SIM_SECTION_VERSION: u32 = 1;
/// Canonical `RENDER` section schema version.
pub const RENDER_SECTION_VERSION: u32 = 1;
/// Maximum number of sections permitted in a single `.lpak` archive.
pub const MAX_SECTIONS: u32 = 16;
/// Hard ceiling on any single uncompressed section payload (`32 MiB`) to prevent zip-bomb OOM.
pub const MAX_SECTION_RAW_BYTES: u64 = 32 * 1024 * 1024;
/// Exact number of RGBA8 entries in the base 1D Palette LUT.
pub const PALETTE_ENTRIES: usize = 256;
/// Exact byte length of a `Palette` section (`256 * 4 = 1024` bytes).
pub const PALETTE_BYTES: usize = PALETTE_ENTRIES * 4;

/// Archive tier: `core.lpak` (contains `SIM`) vs. `chunk_<blake3>.lpak` (`RENDER`/audio only).
#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PackKind {
    Core = 1,
    Chunk = 2,
}

impl PackKind {
    #[inline]
    pub const fn to_u16(self) -> u16 {
        self as u16
    }

    #[inline]
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            1 => Some(Self::Core),
            2 => Some(Self::Chunk),
            _ => None,
        }
    }
}

/// Section payload discriminator inside an `.lpak` archive.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SectionTag {
    Sim = 1,
    Render = 2,
    Palette = 3,
    Audio = 4,
}

impl SectionTag {
    #[inline]
    pub const fn to_u32(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Sim),
            2 => Some(Self::Render),
            3 => Some(Self::Palette),
            4 => Some(Self::Audio),
            _ => None,
        }
    }
}

/// Per-section compression codec.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Compression {
    None = 0,
    Lz4 = 1,
}

impl Compression {
    #[inline]
    pub const fn to_u32(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Lz4),
            _ => None,
        }
    }
}

/// Fixed 88-byte `#[repr(C)]` header at byte offset `0` of every `.lpak` file.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct LpakHeader {
    pub magic: [u8; 4],
    pub version: u16,
    pub kind: u16,
    pub flags: u32,
    pub section_count: u32,
    pub total_size: u64,
    pub sim_hash: [u8; 32],
    pub content_hash: [u8; 32],
}

/// Fixed 64-byte `#[repr(C)]` directory entry immediately following [`LpakHeader`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SectionEntry {
    pub tag: u32,
    pub compression: u32,
    pub offset: u64,
    pub stored_size: u64,
    pub raw_size: u64,
    pub blake3: [u8; 32],
}

/// Fixed 32-byte `#[repr(C)]` header at offset `0` of the uncompressed `SIM` section.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SimSectionHeader {
    pub version: u32,
    pub collider_count: u32,
    pub bvh_node_count: u32,
    pub trigger_count: u32,
    pub script_bytes: u32,
    pub reserved: u32,
    pub world_seed: u64,
}

/// Fixed 40-byte `#[repr(C)]` zero-float collision triangle (`I16F16` vertices + `SurfaceTag`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SimColliderTri {
    pub a: [i32; 3],
    pub b: [i32; 3],
    pub c: [i32; 3],
    pub surface_tag: u8,
    pub _pad: [u8; 3],
}

impl SimColliderTri {
    /// Construct from an [`owo_engine_sim::Triangle`].
    #[inline]
    pub const fn from_sim_triangle(tri: Triangle) -> Self {
        Self {
            a: [tri.a.x.to_bits(), tri.a.y.to_bits(), tri.a.z.to_bits()],
            b: [tri.b.x.to_bits(), tri.b.y.to_bits(), tri.b.z.to_bits()],
            c: [tri.c.x.to_bits(), tri.c.y.to_bits(), tri.c.z.to_bits()],
            surface_tag: tri.surface.to_u8(),
            _pad: [0; 3],
        }
    }

    /// Validate padding, local coordinate bounds, and surface tag, then convert to [`Triangle`].
    pub fn to_sim_triangle(self) -> Result<Triangle, LpakError> {
        if self._pad != [0; 3] {
            return Err(LpakError::NonZeroPadding { section: "SIM" });
        }
        for &coord in self.a.iter().chain(self.b.iter()).chain(self.c.iter()) {
            if !is_valid_local_coord_bits(coord) {
                return Err(LpakError::InvalidCoordOutOfRange { raw_bits: coord });
            }
        }
        let surface = SurfaceTag::from_u8(self.surface_tag)
            .ok_or(LpakError::InvalidSurfaceTag(self.surface_tag))?;
        Ok(Triangle::new(
            FxVec3::new(
                Fixed::from_bits(self.a[0]),
                Fixed::from_bits(self.a[1]),
                Fixed::from_bits(self.a[2]),
            ),
            FxVec3::new(
                Fixed::from_bits(self.b[0]),
                Fixed::from_bits(self.b[1]),
                Fixed::from_bits(self.b[2]),
            ),
            FxVec3::new(
                Fixed::from_bits(self.c[0]),
                Fixed::from_bits(self.c[1]),
                Fixed::from_bits(self.c[2]),
            ),
            surface,
        ))
    }

    /// Tight fixed-point [`FxAabb`] enclosing this triangle.
    #[inline]
    pub const fn aabb(self) -> FxAabb {
        let a = FxVec3::new(
            Fixed::from_bits(self.a[0]),
            Fixed::from_bits(self.a[1]),
            Fixed::from_bits(self.a[2]),
        );
        let b = FxVec3::new(
            Fixed::from_bits(self.b[0]),
            Fixed::from_bits(self.b[1]),
            Fixed::from_bits(self.b[2]),
        );
        let c = FxVec3::new(
            Fixed::from_bits(self.c[0]),
            Fixed::from_bits(self.c[1]),
            Fixed::from_bits(self.c[2]),
        );
        FxAabb::from_min_max(a, b).expand_to_include(c)
    }
}

/// Fixed 32-byte `#[repr(C)]` Static Integer BVH node (`I16F16` bounds).
///
/// When `count > 0`, the node is a leaf referencing `colliders[left_or_first..left_or_first + count]`.
/// When `count == 0`, the node is internal with left child `left_or_first` and right child `left_or_first + 1`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SimBvhNode {
    pub min: [i32; 3],
    pub max: [i32; 3],
    pub left_or_first: u32,
    pub count: u32,
}

impl SimBvhNode {
    /// Tight fixed-point [`FxAabb`] of this BVH node.
    #[inline]
    pub const fn aabb(self) -> FxAabb {
        FxAabb::from_min_max(
            FxVec3::new(
                Fixed::from_bits(self.min[0]),
                Fixed::from_bits(self.min[1]),
                Fixed::from_bits(self.min[2]),
            ),
            FxVec3::new(
                Fixed::from_bits(self.max[0]),
                Fixed::from_bits(self.max[1]),
                Fixed::from_bits(self.max[2]),
            ),
        )
    }
}

/// Fixed 32-byte `#[repr(C)]` integer trigger volume in the `SIM` section.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SimTrigger {
    pub min: [i32; 3],
    pub max: [i32; 3],
    pub trigger_id: u32,
    pub kind: u32,
}

/// Fixed 24-byte `#[repr(C)]` header at offset `0` of an uncompressed `RENDER` section.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct RenderSectionHeader {
    pub version: u32,
    pub mesh_count: u32,
    pub vertex_count: u32,
    pub index_count: u32,
    pub texture_count: u32,
    pub total_vram_bytes: u32,
}

/// Fixed 32-byte `#[repr(C)]` render submesh descriptor.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct RenderMeshDesc {
    pub name_hash: u64,
    pub vertex_offset: u32,
    pub vertex_count: u32,
    pub index_offset: u32,
    pub index_count: u32,
    pub mesh_class: u16,
    pub texture_index: u16,
    pub palette_offset: u16,
    pub flags: u16,
}

/// Fixed 28-byte `#[repr(C)]` low-poly vertex (`I16F16` local coords, SNORM16 normal, UNORM16 UV, RGBA8/palette).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct RenderVertex {
    pub pos: [i32; 3],
    pub normal: [i16; 4],
    pub uv: [u16; 2],
    pub color_rgba: [u8; 4],
}

/// Fixed 24-byte `#[repr(C)]` PS1/N64 CLUT texture descriptor (`Nearest` filter only).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct RenderTextureDesc {
    pub width: u16,
    pub height: u16,
    pub clut_bits: u8,
    pub filter: u8,
    pub _pad: u16,
    pub clut_offset: u32,
    pub clut_len: u32,
    pub pixel_offset: u32,
    pub pixel_len: u32,
}

/// Deterministic 64-bit name hash (first 8 bytes of `blake3(name)` as little-endian `u64`).
pub fn hash_asset_name(name: &str) -> u64 {
    let digest = blake3::hash(name.as_bytes());
    let b = digest.as_bytes();
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

// Compile-time layout assertions to guarantee zero hidden padding and exact ABI sizes.
const _: () = {
    assert!(core::mem::size_of::<LpakHeader>() == 88);
    assert!(core::mem::size_of::<SectionEntry>() == 64);
    assert!(core::mem::size_of::<SimSectionHeader>() == 32);
    assert!(core::mem::size_of::<SimColliderTri>() == 40);
    assert!(core::mem::size_of::<SimBvhNode>() == 32);
    assert!(core::mem::size_of::<SimTrigger>() == 32);
    assert!(core::mem::size_of::<RenderSectionHeader>() == 24);
    assert!(core::mem::size_of::<RenderMeshDesc>() == 32);
    assert!(core::mem::size_of::<RenderVertex>() == 28);
    assert!(core::mem::size_of::<RenderTextureDesc>() == 24);
};
