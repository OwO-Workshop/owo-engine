//! Error types for `.lpak` decoding and offline PS1/N64 asset baking.

use core::fmt;

use crate::budget::{MeshClass, PbrChannel};

/// Fail-closed decoding and structural validation errors for `.lpak` archives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LpakError {
    TruncatedHeader {
        actual: usize,
        expected: usize,
    },
    InvalidMagic([u8; 4]),
    UnsupportedVersion(u16),
    InvalidPackKind(u16),
    NonZeroHeaderFlags(u32),
    TooManySections {
        count: u32,
        max: u32,
    },
    TotalSizeMismatch {
        header: u64,
        actual: usize,
    },
    SectionTableOutOfBounds,
    InvalidSectionTag(u32),
    DuplicateSectionTag(u32),
    InvalidCompression(u32),
    SectionOutOfBounds {
        index: usize,
    },
    SectionRawSizeExceeded {
        index: usize,
        raw_size: u64,
        max: u64,
    },
    ContentHashMismatch,
    CoreMissingSimSection,
    CoreDuplicateSimSection,
    ChunkContainsSimSection,
    SimHashMismatch,
    DecompressFailed {
        index: usize,
    },
    SectionHashMismatch {
        index: usize,
    },
    TruncatedSection {
        section: &'static str,
    },
    InvalidSectionVersion {
        section: &'static str,
        version: u32,
    },
    NonZeroPadding {
        section: &'static str,
    },
    InvalidSurfaceTag(u8),
    InvalidBvhNode {
        index: usize,
    },
    InvalidTrigger {
        index: usize,
    },
    InvalidCoordOutOfRange {
        raw_bits: i32,
    },
    InvalidMeshDescriptor {
        index: usize,
    },
    InvalidTextureDescriptor {
        index: usize,
    },
    InvalidUtf8Scripts,
    IntegerOverflow,
}

impl fmt::Display for LpakError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for LpakError {}

/// Bake-time PS1/N64 "Limit the Canvas" budget and glTF ingestion errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BakeError {
    MeshTriBudgetExceeded {
        name: String,
        class: MeshClass,
        tris: u32,
        max_tris: u32,
    },
    SceneTriBudgetExceeded {
        tris: u32,
        max_tris: u32,
    },
    TextureNonPowerOfTwo {
        name: String,
        width: u32,
        height: u32,
    },
    TextureTooLarge {
        name: String,
        width: u32,
        height: u32,
        max_dim: u16,
    },
    TextureInvalidClutBits {
        name: String,
        bits: u8,
    },
    TextureFilterNotNearest {
        name: String,
    },
    ForbiddenPbrMaterial {
        name: String,
        channel: PbrChannel,
    },
    CoordOutOfRange {
        name: String,
        axis: char,
        limit: i32,
    },
    VertexIndexOverflow {
        name: String,
        vertices: usize,
    },
    CorePackTooLarge {
        size: u64,
        max_size: u64,
    },
    ChunkVramExceeded {
        chunk: String,
        bytes: u32,
        max_bytes: u32,
    },
    InvalidGltf(String),
    MissingGeometry {
        name: String,
    },
    EncodeFailed(LpakError),
}

impl fmt::Display for BakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for BakeError {}

impl From<LpakError> for BakeError {
    fn from(err: LpakError) -> Self {
        Self::EncodeFailed(err)
    }
}
