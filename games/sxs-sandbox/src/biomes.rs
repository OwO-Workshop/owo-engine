//! 4-Biome streaming manifest, 256-entry 1D Palette LUTs, Hero SxS & Climb/Jump/Race
//! modular kit metadata, and deterministic zero-float `SIM` colliders/triggers for `GAME-03`.

use owo_engine_asset::{
    ChunkId, ChunkPriority, DEFAULT_MAX_LOCAL_COORD, MeshClass, PALETTE_ENTRIES, SimColliderTri,
    SimTrigger,
};
use owo_engine_math::{Fixed, FxVec3, WorldVec3};
use owo_engine_sim::{StaticBvh, SurfaceTag, Triangle};

/// Canonical biome count for `games/sxs-sandbox/`.
pub const BIOME_COUNT: usize = 4;

/// Canonical streaming zone width along `X` in meters (`[-128, 128]`).
pub const ZONE_HALF_WIDTH_M: i32 = 128;

/// Canonical streaming zone length along `Z` in meters (`256 m` per biome).
pub const ZONE_LENGTH_M: i32 = 256;

/// World seed for the 4-biome SxS sandbox (`core.lpak` `SIM` section).
pub const SANDBOX_WORLD_SEED: u64 = 0x5358_5330_0003_0038;

/// Trigger kind discriminant for biome zone entry/presence volumes.
pub const BIOME_TRIGGER_KIND: u32 = 1;

/// The 4 canonical streaming biomes of `games/sxs-sandbox/`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BiomeId {
    RedRockCanyon = 0,
    DesertDunes = 1,
    AlpineMudForest = 2,
    GlacierRidge = 3,
}

impl BiomeId {
    /// All 4 biomes in canonical traversal order along `+Z`.
    pub const ALL: [Self; BIOME_COUNT] = [
        Self::RedRockCanyon,
        Self::DesertDunes,
        Self::AlpineMudForest,
        Self::GlacierRidge,
    ];

    /// Canonical `game.toml` slug for this biome.
    #[inline]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::RedRockCanyon => "red-rock-canyon",
            Self::DesertDunes => "desert-dunes",
            Self::AlpineMudForest => "alpine-mud-forest",
            Self::GlacierRidge => "glacier-ridge",
        }
    }

    /// Human-readable biome display name.
    #[inline]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::RedRockCanyon => "Red-Rock Canyon",
            Self::DesertDunes => "Desert Dunes",
            Self::AlpineMudForest => "Alpine Mud & Forest",
            Self::GlacierRidge => "Glacier Ridge",
        }
    }

    /// Primary driving surface tag for this biome.
    #[inline]
    pub const fn primary_surface(self) -> SurfaceTag {
        match self {
            Self::RedRockCanyon => SurfaceTag::Rock,
            Self::DesertDunes => SurfaceTag::Sand,
            Self::AlpineMudForest => SurfaceTag::Mud,
            Self::GlacierRidge => SurfaceTag::Snow,
        }
    }

    /// Secondary driving surface tag for this biome (gravel/salt/wood/ice).
    #[inline]
    pub const fn secondary_surface(self) -> SurfaceTag {
        match self {
            Self::RedRockCanyon => SurfaceTag::Ground,
            Self::DesertDunes => SurfaceTag::Ground,
            Self::AlpineMudForest => SurfaceTag::Wood,
            Self::GlacierRidge => SurfaceTag::Ice,
        }
    }

    /// Convert a `game.toml` biome slug into a [`BiomeId`].
    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug {
            "red-rock-canyon" => Some(Self::RedRockCanyon),
            "desert-dunes" => Some(Self::DesertDunes),
            "alpine-mud-forest" => Some(Self::AlpineMudForest),
            "glacier-ridge" => Some(Self::GlacierRidge),
            _ => None,
        }
    }

    /// Convert a `u8` discriminant into a [`BiomeId`].
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::RedRockCanyon),
            1 => Some(Self::DesertDunes),
            2 => Some(Self::AlpineMudForest),
            3 => Some(Self::GlacierRidge),
            _ => None,
        }
    }

    /// Zero-based array index (`0..4`).
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Spatial bounds and metadata for a single streaming biome zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BiomeZone {
    pub id: BiomeId,
    pub min_x: i32,
    pub max_x: i32,
    pub min_z: i32,
    pub max_z: i32,
    pub center_x: i32,
    pub center_z: i32,
    pub trigger_id: u32,
}

impl BiomeZone {
    /// Squared integer distance in meters from `(px, pz)` to this zone's XZ AABB (`0` if inside).
    #[inline]
    pub const fn distance_sq_xz(&self, px: i64, pz: i64) -> u64 {
        let dx = if px < self.min_x as i64 {
            (self.min_x as i64).saturating_sub(px)
        } else if px > self.max_x as i64 {
            px.saturating_sub(self.max_x as i64)
        } else {
            0
        };
        let dz = if pz < self.min_z as i64 {
            (self.min_z as i64).saturating_sub(pz)
        } else if pz > self.max_z as i64 {
            pz.saturating_sub(self.max_z as i64)
        } else {
            0
        };
        let dx_u = dx.unsigned_abs();
        let dz_u = dz.unsigned_abs();
        dx_u.saturating_mul(dx_u)
            .saturating_add(dz_u.saturating_mul(dz_u))
    }
}

/// Canonical contiguous 4-biome spatial layout along `+Z` (all coords strictly within `|coord| <= 16384`).
pub const BIOME_ZONES: [BiomeZone; BIOME_COUNT] = [
    BiomeZone {
        id: BiomeId::RedRockCanyon,
        min_x: -ZONE_HALF_WIDTH_M,
        max_x: ZONE_HALF_WIDTH_M,
        min_z: -ZONE_HALF_WIDTH_M,
        max_z: -ZONE_HALF_WIDTH_M + ZONE_LENGTH_M,
        center_x: 0,
        center_z: 0,
        trigger_id: 1001,
    },
    BiomeZone {
        id: BiomeId::DesertDunes,
        min_x: -ZONE_HALF_WIDTH_M,
        max_x: ZONE_HALF_WIDTH_M,
        min_z: -ZONE_HALF_WIDTH_M + ZONE_LENGTH_M,
        max_z: -ZONE_HALF_WIDTH_M + ZONE_LENGTH_M * 2,
        center_x: 0,
        center_z: ZONE_LENGTH_M,
        trigger_id: 1002,
    },
    BiomeZone {
        id: BiomeId::AlpineMudForest,
        min_x: -ZONE_HALF_WIDTH_M,
        max_x: ZONE_HALF_WIDTH_M,
        min_z: -ZONE_HALF_WIDTH_M + ZONE_LENGTH_M * 2,
        max_z: -ZONE_HALF_WIDTH_M + ZONE_LENGTH_M * 3,
        center_x: 0,
        center_z: ZONE_LENGTH_M * 2,
        trigger_id: 1003,
    },
    BiomeZone {
        id: BiomeId::GlacierRidge,
        min_x: -ZONE_HALF_WIDTH_M,
        max_x: ZONE_HALF_WIDTH_M,
        min_z: -ZONE_HALF_WIDTH_M + ZONE_LENGTH_M * 3,
        max_z: -ZONE_HALF_WIDTH_M + ZONE_LENGTH_M * 4,
        center_x: 0,
        center_z: ZONE_LENGTH_M * 3,
        trigger_id: 1004,
    },
];

/// Type-safe total mapping from all 4 [`BiomeId`]s to their baked [`ChunkId`]s,
/// making missing or out-of-order biome chunk registries unrepresentable (`PROG-100`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BiomeChunkMap {
    pub red_rock_canyon: ChunkId,
    pub desert_dunes: ChunkId,
    pub alpine_mud_forest: ChunkId,
    pub glacier_ridge: ChunkId,
}

impl BiomeChunkMap {
    /// Return the [`ChunkId`] for `biome`.
    #[inline]
    pub const fn get(&self, biome: BiomeId) -> ChunkId {
        match biome {
            BiomeId::RedRockCanyon => self.red_rock_canyon,
            BiomeId::DesertDunes => self.desert_dunes,
            BiomeId::AlpineMudForest => self.alpine_mud_forest,
            BiomeId::GlacierRidge => self.glacier_ridge,
        }
    }

    /// Return all 4 `(BiomeId, ChunkId)` pairs in canonical [`BiomeId::ALL`] order.
    #[inline]
    pub const fn entries(&self) -> [(BiomeId, ChunkId); BIOME_COUNT] {
        [
            (BiomeId::RedRockCanyon, self.red_rock_canyon),
            (BiomeId::DesertDunes, self.desert_dunes),
            (BiomeId::AlpineMudForest, self.alpine_mud_forest),
            (BiomeId::GlacierRidge, self.glacier_ridge),
        ]
    }
}

/// Return the canonical [`BiomeZone`] descriptor for `id`.
#[inline]
pub const fn biome_zone(id: BiomeId) -> &'static BiomeZone {
    &BIOME_ZONES[id.index()]
}

/// Resolve the active [`BiomeId`] for a Z coordinate in meters (clamps outside bounds).
#[inline]
pub const fn biome_at_z(z_m: i64) -> BiomeId {
    if z_m < 128 {
        BiomeId::RedRockCanyon
    } else if z_m < 384 {
        BiomeId::DesertDunes
    } else if z_m < 640 {
        BiomeId::AlpineMudForest
    } else {
        BiomeId::GlacierRidge
    }
}

/// Resolve the active [`BiomeId`] for any `I48F16` world position (clamps outside bounds to nearest zone).
#[inline]
pub const fn biome_at_world_pos(pos: WorldVec3) -> BiomeId {
    biome_at_z(pos.z.to_bits() >> 16)
}

/// Build camera-distance-ranked [`ChunkPriority`] entries for all biome chunks (zero-float).
pub fn chunk_priorities_for_pos(
    cam_pos: WorldVec3,
    biome_chunks: &BiomeChunkMap,
    visible_radius_m: u32,
) -> Vec<ChunkPriority> {
    let px = cam_pos.x.to_bits() >> 16;
    let pz = cam_pos.z.to_bits() >> 16;
    let radius_sq = u64::from(visible_radius_m).saturating_mul(u64::from(visible_radius_m));

    biome_chunks
        .entries()
        .into_iter()
        .map(|(biome, id)| {
            let zone = biome_zone(biome);
            let distance_sq = zone.distance_sq_xz(px, pz);
            ChunkPriority {
                id,
                distance_sq,
                visible: distance_sq <= radius_sq,
            }
        })
        .collect()
}

/// Gameplay role of a modular prop kit piece.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KitCategory {
    Climb = 0,
    Jump = 1,
    Race = 2,
}

/// Metadata for one modular Climb/Jump/Race prop kit piece (`MeshClass::Prop`, `<= 400` tris).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModularKitPiece {
    pub name: &'static str,
    pub category: KitCategory,
    pub biome: BiomeId,
    pub mesh_class: MeshClass,
    pub surface: SurfaceTag,
    pub max_tris: u32,
    /// Half-extents in decimeters (`10 = 1.0 m`) to keep metadata strictly integer.
    pub half_extents_dm: [i32; 3],
    /// Local anchor offset inside the biome zone in meters (`x, y, z`).
    pub anchor_m: [i32; 3],
    /// 1D Palette LUT index (`0..=255`).
    pub palette_index: u8,
}

/// Canonical 12-piece modular kit catalog (Climb + Jump + Race across all 4 biomes).
pub const MODULAR_KIT_CATALOG: [ModularKitPiece; 12] = [
    // Red-Rock Canyon
    ModularKitPiece {
        name: "canyon_slickrock_ledge",
        category: KitCategory::Climb,
        biome: BiomeId::RedRockCanyon,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Rock,
        max_tris: 96,
        half_extents_dm: [45, 12, 35],
        anchor_m: [-18, 0, -32],
        palette_index: 232,
    },
    ModularKitPiece {
        name: "canyon_boulder_kicker",
        category: KitCategory::Jump,
        biome: BiomeId::RedRockCanyon,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Rock,
        max_tris: 84,
        half_extents_dm: [30, 14, 40],
        anchor_m: [18, 0, 24],
        palette_index: 234,
    },
    ModularKitPiece {
        name: "canyon_start_gantry",
        category: KitCategory::Race,
        biome: BiomeId::RedRockCanyon,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Ground,
        max_tris: 112,
        half_extents_dm: [65, 40, 12],
        anchor_m: [0, 0, -64],
        palette_index: 250,
    },
    // Desert Dunes
    ModularKitPiece {
        name: "dune_sand_berm",
        category: KitCategory::Climb,
        biome: BiomeId::DesertDunes,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Sand,
        max_tris: 96,
        half_extents_dm: [50, 15, 30],
        anchor_m: [-20, 0, 200],
        palette_index: 236,
    },
    ModularKitPiece {
        name: "dune_tabletop_ramp",
        category: KitCategory::Jump,
        biome: BiomeId::DesertDunes,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Sand,
        max_tris: 96,
        half_extents_dm: [40, 18, 55],
        anchor_m: [16, 0, 260],
        palette_index: 237,
    },
    ModularKitPiece {
        name: "dune_checkpoint_pylon",
        category: KitCategory::Race,
        biome: BiomeId::DesertDunes,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Ground,
        max_tris: 72,
        half_extents_dm: [10, 45, 10],
        anchor_m: [0, 0, 320],
        palette_index: 251,
    },
    // Alpine Mud & Forest
    ModularKitPiece {
        name: "alpine_log_bridge",
        category: KitCategory::Climb,
        biome: BiomeId::AlpineMudForest,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Wood,
        max_tris: 120,
        half_extents_dm: [32, 8, 60],
        anchor_m: [-14, 0, 460],
        palette_index: 242,
    },
    ModularKitPiece {
        name: "alpine_mud_kicker",
        category: KitCategory::Jump,
        biome: BiomeId::AlpineMudForest,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Mud,
        max_tris: 88,
        half_extents_dm: [35, 14, 38],
        anchor_m: [20, 0, 520],
        palette_index: 240,
    },
    ModularKitPiece {
        name: "alpine_switchback_barrier",
        category: KitCategory::Race,
        biome: BiomeId::AlpineMudForest,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Wood,
        max_tris: 80,
        half_extents_dm: [55, 12, 8],
        anchor_m: [0, 0, 580],
        palette_index: 243,
    },
    // Glacier Ridge
    ModularKitPiece {
        name: "glacier_ice_shelf",
        category: KitCategory::Climb,
        biome: BiomeId::GlacierRidge,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Ice,
        max_tris: 96,
        half_extents_dm: [48, 12, 40],
        anchor_m: [-16, 0, 710],
        palette_index: 247,
    },
    ModularKitPiece {
        name: "glacier_gap_ramp",
        category: KitCategory::Jump,
        biome: BiomeId::GlacierRidge,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Snow,
        max_tris: 92,
        half_extents_dm: [38, 20, 50],
        anchor_m: [14, 0, 770],
        palette_index: 246,
    },
    ModularKitPiece {
        name: "glacier_finish_gantry",
        category: KitCategory::Race,
        biome: BiomeId::GlacierRidge,
        mesh_class: MeshClass::Prop,
        surface: SurfaceTag::Ice,
        max_tris: 112,
        half_extents_dm: [65, 42, 12],
        anchor_m: [0, 0, 832],
        palette_index: 252,
    },
];

/// Metadata for one procedural low-poly hero SxS sub-assembly (`MeshClass::Hero`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeroSxsPart {
    pub name: &'static str,
    pub mesh_class: MeshClass,
    pub instance_count: u32,
    pub max_tris_per_instance: u32,
    pub palette_index: u8,
}

/// Canonical 6-part procedural Hero SxS assembly (`<= 3,000` aggregate hero triangles).
pub const HERO_SXS_PARTS: [HeroSxsPart; 6] = [
    HeroSxsPart {
        name: "sxs_hero_chassis",
        mesh_class: MeshClass::Hero,
        instance_count: 1,
        max_tris_per_instance: 360,
        palette_index: 249,
    },
    HeroSxsPart {
        name: "sxs_hero_rollcage",
        mesh_class: MeshClass::Hero,
        instance_count: 1,
        max_tris_per_instance: 280,
        palette_index: 253,
    },
    HeroSxsPart {
        name: "sxs_hero_front_a_arm",
        mesh_class: MeshClass::Hero,
        instance_count: 2,
        max_tris_per_instance: 96,
        palette_index: 252,
    },
    HeroSxsPart {
        name: "sxs_hero_rear_trailing_arm",
        mesh_class: MeshClass::Hero,
        instance_count: 2,
        max_tris_per_instance: 96,
        palette_index: 254,
    },
    HeroSxsPart {
        name: "sxs_hero_coilover",
        mesh_class: MeshClass::Hero,
        instance_count: 4,
        max_tris_per_instance: 112,
        palette_index: 250,
    },
    HeroSxsPart {
        name: "sxs_hero_wheel_tire",
        mesh_class: MeshClass::Hero,
        instance_count: 4,
        max_tris_per_instance: 180,
        palette_index: 253,
    },
];

/// Aggregate maximum hero SxS triangle budget across all 14 rendered hero sub-assembly instances.
pub const fn hero_sxs_max_total_tris() -> u32 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i < HERO_SXS_PARTS.len() {
        sum = sum.saturating_add(
            HERO_SXS_PARTS[i]
                .instance_count
                .saturating_mul(HERO_SXS_PARTS[i].max_tris_per_instance),
        );
        i += 1;
    }
    sum
}

/// Build the shared 256-entry RGBA8 1D Palette LUT bundled in `core.lpak`.
pub fn base_sandbox_palette() -> [[u8; 4]; PALETTE_ENTRIES] {
    let mut entries = [[0u8; 4]; PALETTE_ENTRIES];

    // 0..16: 16-step grayscale ramp.
    for (i, slot) in entries.iter_mut().take(16).enumerate() {
        let v = u8::try_from((i * 255) / 15).unwrap_or(255);
        *slot = [v, v, v, 255];
    }

    // 16..232: deterministic 6x6x6 RGB cube (216 colors).
    let mut idx = 16;
    for r in 0..6u8 {
        for g in 0..6u8 {
            for b in 0..6u8 {
                entries[idx] = [r * 51, g * 51, b * 51, 255];
                idx += 1;
            }
        }
    }

    // 232..256: 24 curated SxS + 4-biome accent entries.
    let accents: [[u8; 4]; 24] = [
        [184, 78, 48, 255],   // 232: red-rock slickrock
        [152, 62, 38, 255],   // 233: canyon shadow
        [214, 118, 72, 255],  // 234: sunlit sandstone
        [124, 98, 86, 255],   // 235: canyon gravel
        [228, 198, 138, 255], // 236: desert dune sand
        [242, 224, 178, 255], // 237: dune crest
        [236, 236, 224, 255], // 238: salt flat
        [196, 158, 96, 255],  // 239: desert ochre
        [78, 56, 40, 255],    // 240: alpine deep mud
        [106, 78, 52, 255],   // 241: alpine dirt
        [132, 92, 54, 255],   // 242: timber log bridge
        [42, 94, 48, 255],    // 243: alpine pine
        [64, 128, 62, 255],   // 244: alpine moss
        [92, 152, 74, 255],   // 245: meadow grass
        [232, 242, 250, 255], // 246: glacier snow
        [168, 212, 238, 255], // 247: glacier ice
        [112, 172, 214, 255], // 248: deep glacier crevasse
        [220, 44, 44, 255],   // 249: SxS hero chassis red
        [244, 184, 28, 255],  // 250: hazard/coilover yellow
        [44, 128, 224, 255],  // 251: checkpoint cobalt
        [238, 108, 36, 255],  // 252: racing orange
        [36, 38, 44, 255],    // 253: tire rubber / rollcage
        [180, 188, 196, 255], // 254: brushed alloy
        [255, 255, 255, 255], // 255: pure white
    ];
    entries[232..256].copy_from_slice(&accents);
    entries
}

/// Apply bounded integer RGB tinting without floats.
#[inline]
fn tint_rgb(rgba: [u8; 4], dr: i16, dg: i16, db: i16) -> [u8; 4] {
    let clamp_u8 = |v: i16| -> u8 { u8::try_from(v.clamp(0, 255)).unwrap_or(255) };
    [
        clamp_u8(i16::from(rgba[0]) + dr),
        clamp_u8(i16::from(rgba[1]) + dg),
        clamp_u8(i16::from(rgba[2]) + db),
        255,
    ]
}

/// Build the biome-specific 256-entry RGBA8 1D Palette LUT baked into each `chunk_<blake3>.lpak`.
pub fn biome_palette(biome: BiomeId) -> [[u8; 4]; PALETTE_ENTRIES] {
    let mut entries = base_sandbox_palette();
    let (dr, dg, db, sky_tint): (i16, i16, i16, [u8; 4]) = match biome {
        BiomeId::RedRockCanyon => (18, -4, -14, [238, 168, 118, 255]),
        BiomeId::DesertDunes => (16, 10, -10, [246, 226, 172, 255]),
        BiomeId::AlpineMudForest => (-12, 10, -6, [148, 184, 158, 255]),
        BiomeId::GlacierRidge => (-14, 4, 22, [196, 228, 250, 255]),
    };

    for slot in entries.iter_mut().take(232).skip(16) {
        *slot = tint_rgb(*slot, dr, dg, db);
    }

    // Reserve index 15 as each biome's sunlit atmospheric accent while keeping 0..15 grayscale.
    entries[15] = sky_tint;
    entries
}

/// Validate that a 256-entry 1D Palette LUT is opaque and contains sufficient color diversity.
pub fn validate_palette_lut(palette: &[[u8; 4]; PALETTE_ENTRIES]) -> bool {
    if palette.iter().any(|c| c[3] != 255) {
        return false;
    }
    let mut unique = std::collections::BTreeSet::new();
    for &c in palette {
        unique.insert(c);
    }
    unique.len() >= 32
}

/// Deterministic integer terrain height in `I16F16` fixed-point at grid vertex `(x_m, z_m)`.
///
/// Kept smooth across biome transitions (`z = 128, 384, 640`) so the SxS crosses all 4 biomes
/// seamlessly without step discontinuities. Overflow-safe across the full `i32` domain.
pub fn biome_terrain_height(x_m: i32, z_m: i32) -> Fixed {
    // Pin biome seams (`z = -128, 128, 384, 640, 896`) to exact `0` elevation for watertight joins.
    if matches!(z_m, -128 | 128 | 384 | 640 | 896) {
        return Fixed::ZERO;
    }

    // Keep center driving corridor (`|x| <= 32`) gently undulating; add bounded banking outside.
    let abs_x = i64::from(x_m).abs().min(i64::from(ZONE_HALF_WIDTH_M));
    let bank_cm = if abs_x > 32 { (abs_x - 32) * 3 } else { 0 };

    // Smooth wave using integer triangle wave (period 64m, zero floats).
    let z64 = i64::from(z_m);
    let phase = (z64.rem_euclid(64) - 32).abs(); // 0..=32
    let wave_cm = match biome_at_z(z64) {
        BiomeId::RedRockCanyon => (phase * 12) / 32, // 0..12 cm slickrock ribs
        BiomeId::DesertDunes => (phase * 24) / 32,   // 0..24 cm rolling sand swells
        BiomeId::AlpineMudForest => (phase * 18) / 32, // 0..18 cm mud ruts
        BiomeId::GlacierRidge => (phase * 14) / 32,  // 0..14 cm glacial ridges
    };

    let total_cm = i32::try_from(wave_cm + bank_cm).unwrap_or(i32::MAX);
    Fixed::saturating_from_ratio(total_cm, 100)
}

/// Build deterministic zero-float `SIM` collider triangles covering all 4 streaming biomes.
///
/// Spans the exact same `[-128, 128]` X and `[-128, 896]` Z footprint as [`BIOME_ZONES`] and the
/// visual terrain meshes. All vertex coordinates strictly satisfy `|coord| <= 16384`.
pub fn build_four_biome_sim_colliders() -> Vec<SimColliderTri> {
    const STEP_M: i16 = 32;
    const X_MIN: i16 = -128;
    const X_MAX: i16 = 128;
    const Z_MIN: i16 = -128;
    const Z_MAX: i16 = 896;

    let mut tris = Vec::new();

    let mut z = Z_MIN;
    while z < Z_MAX {
        let z_next = z + STEP_M;
        let mid_z = i64::from(z) + i64::from(STEP_M / 2);
        let biome = biome_at_z(mid_z);

        let mut x = X_MIN;
        while x < X_MAX {
            let x_next = x + STEP_M;
            // Outer shoulder lanes (`x < -64` or `x >= 64`) use each biome's secondary surface
            // (Ground/Wood/Ice) so all 7 surface tags are represented across the full width.
            let surface = if !(-64..64).contains(&x) {
                biome.secondary_surface()
            } else {
                biome.primary_surface()
            };

            let y00 = biome_terrain_height(i32::from(x), i32::from(z));
            let y10 = biome_terrain_height(i32::from(x_next), i32::from(z));
            let y11 = biome_terrain_height(i32::from(x_next), i32::from(z_next));
            let y01 = biome_terrain_height(i32::from(x), i32::from(z_next));

            let p00 = FxVec3::new(Fixed::from_int(x), y00, Fixed::from_int(z));
            let p10 = FxVec3::new(Fixed::from_int(x_next), y10, Fixed::from_int(z));
            let p11 = FxVec3::new(Fixed::from_int(x_next), y11, Fixed::from_int(z_next));
            let p01 = FxVec3::new(Fixed::from_int(x), y01, Fixed::from_int(z_next));

            // Counter-clockwise upward-facing winding (+Y normal).
            tris.push(SimColliderTri::from_sim_triangle(Triangle::new(
                p00, p01, p11, surface,
            )));
            tris.push(SimColliderTri::from_sim_triangle(Triangle::new(
                p00, p11, p10, surface,
            )));

            x = x_next;
        }
        z = z_next;
    }

    tris
}

/// Build the 4 biome zone `SimTrigger` volumes for `core.lpak`.
pub fn build_four_biome_triggers() -> Vec<SimTrigger> {
    BIOME_ZONES
        .iter()
        .map(|zone| {
            debug_assert!(zone.min_x.abs() <= DEFAULT_MAX_LOCAL_COORD);
            debug_assert!(zone.max_x.abs() <= DEFAULT_MAX_LOCAL_COORD);
            debug_assert!(zone.min_z.abs() <= DEFAULT_MAX_LOCAL_COORD);
            debug_assert!(zone.max_z.abs() <= DEFAULT_MAX_LOCAL_COORD);
            SimTrigger {
                min: [
                    Fixed::saturating_from_ratio(zone.min_x, 1).to_bits(),
                    Fixed::from_int(-16).to_bits(),
                    Fixed::saturating_from_ratio(zone.min_z, 1).to_bits(),
                ],
                max: [
                    Fixed::saturating_from_ratio(zone.max_x, 1).to_bits(),
                    Fixed::from_int(64).to_bits(),
                    Fixed::saturating_from_ratio(zone.max_z, 1).to_bits(),
                ],
                trigger_id: zone.trigger_id,
                kind: BIOME_TRIGGER_KIND,
            }
        })
        .collect()
}

/// Build the `owo-engine-sim` [`StaticBvh`] for the contiguous 4-biome world.
pub fn build_four_biome_bvh() -> StaticBvh {
    let sim_tris: Vec<Triangle> = build_four_biome_sim_colliders()
        .into_iter()
        .map(|tri| {
            tri.to_sim_triangle()
                .expect("four-biome SIM colliders satisfy local coordinate and surface invariants")
        })
        .collect();
    StaticBvh::build(&sim_tris).expect("four-biome SIM colliders build a valid StaticBvh")
}
