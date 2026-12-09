//! Zero-float, zero-`i128` git-friendly Scene IR with canonical `.ron` and `.toml` codecs.

use std::collections::BTreeMap;

use owo_engine_math::{Angle, Fixed, FxVec3, WorldCoord, WorldVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::IrError;

/// Current Scene IR schema version.
pub const SCENE_IR_VERSION: u32 = 1;
/// Hard input size cap (`4 MiB`) enforced fail-closed on `.ron`/`.toml` decode.
pub const MAX_IR_BYTES: usize = 4 * 1024 * 1024;
/// Hard entity cap matching runtime [`crate::BakedWorld`] pool capacity.
pub const MAX_SCENE_ENTITIES: usize = 256;
/// Hard component cap per entity.
pub const MAX_COMPONENTS_PER_ENTITY: usize = 32;
/// Hard local coordinate ceiling (`|coord| <= 16384`).
pub const DEFAULT_MAX_LOCAL_COORD: i32 = 16_384;
/// `16384` in `I48F16` raw bits (`16384 * 65536`).
pub const MAX_LOCAL_COORD_BITS: i64 = (DEFAULT_MAX_LOCAL_COORD as i64) << 16;

const DEFAULT_SCALE_ONE_BITS: i32 = 1 << 16;

/// Supported human/agent-editable text serialization formats for [`SceneIr`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SceneFormat {
    Ron,
    Toml,
}

/// Deterministic `I48F16` 3D world position stored as exact raw fixed-point bits (`1.0 == 65536`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct IrWorldVec3 {
    pub x_bits: i64,
    pub y_bits: i64,
    pub z_bits: i64,
}

impl IrWorldVec3 {
    /// Construct from whole integer world units (`x`, `y`, `z` shifted by 16 fractional bits).
    #[inline]
    pub const fn from_ints(x: i32, y: i32, z: i32) -> Self {
        Self {
            x_bits: (x as i64) << 16,
            y_bits: (y as i64) << 16,
            z_bits: (z as i64) << 16,
        }
    }

    /// Construct from raw `I48F16` fixed-point bits.
    #[inline]
    pub const fn from_bits(x_bits: i64, y_bits: i64, z_bits: i64) -> Self {
        Self {
            x_bits,
            y_bits,
            z_bits,
        }
    }

    /// Convert from [`WorldVec3`].
    #[inline]
    pub const fn from_world_vec3(v: WorldVec3) -> Self {
        Self {
            x_bits: v.x.to_bits(),
            y_bits: v.y.to_bits(),
            z_bits: v.z.to_bits(),
        }
    }

    /// Convert to [`WorldVec3`].
    #[inline]
    pub const fn to_world_vec3(self) -> WorldVec3 {
        WorldVec3::new(
            WorldCoord::from_bits(self.x_bits),
            WorldCoord::from_bits(self.y_bits),
            WorldCoord::from_bits(self.z_bits),
        )
    }
}

/// Deterministic `I16F16` 3D vector stored as exact raw fixed-point bits (`1.0 == 65536`).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct IrFixedVec3 {
    pub x_bits: i32,
    pub y_bits: i32,
    pub z_bits: i32,
}

impl Default for IrFixedVec3 {
    fn default() -> Self {
        Self::one()
    }
}

impl IrFixedVec3 {
    /// Unit vector `(1.0, 1.0, 1.0)` in `I16F16`.
    #[inline]
    pub const fn one() -> Self {
        Self {
            x_bits: DEFAULT_SCALE_ONE_BITS,
            y_bits: DEFAULT_SCALE_ONE_BITS,
            z_bits: DEFAULT_SCALE_ONE_BITS,
        }
    }

    /// Construct from integer units (`I16F16` saturating conversion).
    #[inline]
    pub const fn from_ints(x: i16, y: i16, z: i16) -> Self {
        Self {
            x_bits: Fixed::from_int(x).to_bits(),
            y_bits: Fixed::from_int(y).to_bits(),
            z_bits: Fixed::from_int(z).to_bits(),
        }
    }

    /// Construct from raw `I16F16` fixed-point bits.
    #[inline]
    pub const fn from_bits(x_bits: i32, y_bits: i32, z_bits: i32) -> Self {
        Self {
            x_bits,
            y_bits,
            z_bits,
        }
    }

    /// Convert from [`FxVec3`].
    #[inline]
    pub const fn from_fx_vec3(v: FxVec3) -> Self {
        Self {
            x_bits: v.x.to_bits(),
            y_bits: v.y.to_bits(),
            z_bits: v.z.to_bits(),
        }
    }

    /// Convert to [`FxVec3`].
    #[inline]
    pub const fn to_fx_vec3(self) -> FxVec3 {
        FxVec3::new(
            Fixed::from_bits(self.x_bits),
            Fixed::from_bits(self.y_bits),
            Fixed::from_bits(self.z_bits),
        )
    }
}

/// Fixed-point spatial transform for an entity in [`SceneIr`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TransformIr {
    pub yaw_bam: u32,
    pub position: IrWorldVec3,
    pub scale: IrFixedVec3,
}

impl TransformIr {
    /// Read yaw as a typed [`Angle`] BAM value.
    #[inline]
    pub const fn yaw_angle(self) -> Angle {
        Angle::from_bits(self.yaw_bam)
    }
}

/// Reflected entity component variants supported in editable [`SceneIr`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComponentIr {
    MeshRef {
        asset_path: String,
        palette_index: u8,
        cast_shadow: bool,
    },
    ScriptRef {
        script_path: String,
        entry_hook: String,
    },
    Collider {
        is_static: bool,
        surface_tag: u16,
        half_extents: IrFixedVec3,
    },
    Trigger {
        event_name: String,
        half_extents: IrFixedVec3,
    },
    Tag {
        value: String,
    },
}

/// Editable entity record in [`SceneIr`].
///
/// Scalar fields precede table/map fields so TOML serialization never emits values after tables.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityIr {
    pub id: String,
    pub enabled: bool,
    pub transform: TransformIr,
    #[serde(default)]
    pub components: BTreeMap<String, ComponentIr>,
}

impl EntityIr {
    /// Construct an enabled entity at the origin with unit scale and no components.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            enabled: true,
            transform: TransformIr::default(),
            components: BTreeMap::new(),
        }
    }
}

/// Editable git-friendly Scene IR root document.
///
/// `world_seed` is stored as `i64` so all 64-bit seeds round-trip through TOML without
/// `u64 > i64::MAX` overflow; use [`SceneIr::world_seed_u64`] for `SimHeader`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SceneIr {
    pub schema_version: u32,
    pub name: String,
    pub world_seed: i64,
    #[serde(default)]
    pub entities: Vec<EntityIr>,
}

impl Default for SceneIr {
    fn default() -> Self {
        Self::new("untitled", 0)
    }
}

impl SceneIr {
    /// Create an empty v1 scene with `name` and `world_seed`.
    pub fn new(name: impl Into<String>, world_seed: i64) -> Self {
        Self {
            schema_version: SCENE_IR_VERSION,
            name: name.into(),
            world_seed,
            entities: Vec::new(),
        }
    }

    /// Reinterpret `world_seed` bits as `u64` for `owo_engine_sim::SimHeader`.
    #[inline]
    pub const fn world_seed_u64(&self) -> u64 {
        u64::from_le_bytes(self.world_seed.to_le_bytes())
    }

    /// Return a canonically ordered copy (entities sorted by UTF-8 `id`).
    pub fn canonicalized(&self) -> Self {
        let mut copy = self.clone();
        copy.entities.sort_by(|a, b| a.id.cmp(&b.id));
        copy
    }

    /// Encode this scene into canonical, git-friendly `.ron` text (`\n` line endings).
    pub fn to_ron(&self) -> Result<String, IrError> {
        let canonical = self.canonicalized();
        let pretty = ron::ser::PrettyConfig::new()
            .new_line("\n".to_string())
            .indentor("  ".to_string());
        ron::ser::to_string_pretty(&canonical, pretty)
            .map_err(|err| IrError::RonEncode(err.to_string()))
    }

    /// Decode a `.ron` scene document with fail-closed size, version, and capacity checks.
    pub fn from_ron(src: &str) -> Result<Self, IrError> {
        check_input_bounds(src)?;
        let scene: Self = ron::from_str(src).map_err(|err| IrError::RonDecode(err.to_string()))?;
        check_decoded_scene(&scene)?;
        Ok(scene)
    }

    /// Encode this scene into canonical, git-friendly `.toml` text.
    pub fn to_toml(&self) -> Result<String, IrError> {
        let canonical = self.canonicalized();
        toml::to_string_pretty(&canonical).map_err(|err| IrError::TomlEncode(err.to_string()))
    }

    /// Decode a `.toml` scene document with fail-closed size, version, and capacity checks.
    pub fn from_toml(src: &str) -> Result<Self, IrError> {
        check_input_bounds(src)?;
        let scene: Self =
            toml::from_str(src).map_err(|err| IrError::TomlDecode(err.to_string()))?;
        check_decoded_scene(&scene)?;
        Ok(scene)
    }

    /// Encode to the requested [`SceneFormat`].
    pub fn to_format(&self, format: SceneFormat) -> Result<String, IrError> {
        match format {
            SceneFormat::Ron => self.to_ron(),
            SceneFormat::Toml => self.to_toml(),
        }
    }

    /// Decode from the requested [`SceneFormat`].
    pub fn from_format(src: &str, format: SceneFormat) -> Result<Self, IrError> {
        match format {
            SceneFormat::Ron => Self::from_ron(src),
            SceneFormat::Toml => Self::from_toml(src),
        }
    }

    /// Compute the deterministic `blake3` hash of the canonical RON representation.
    pub fn ir_hash(&self) -> Result<[u8; 32], IrError> {
        let ron_text = self.to_ron()?;
        Ok(*blake3::hash(ron_text.as_bytes()).as_bytes())
    }
}

fn check_input_bounds(src: &str) -> Result<(), IrError> {
    if src.len() > MAX_IR_BYTES {
        return Err(IrError::InputTooLarge {
            actual: src.len(),
            max: MAX_IR_BYTES,
        });
    }
    Ok(())
}

fn check_decoded_scene(scene: &SceneIr) -> Result<(), IrError> {
    if scene.schema_version != SCENE_IR_VERSION {
        return Err(IrError::UnsupportedSchemaVersion {
            found: scene.schema_version,
            supported: SCENE_IR_VERSION,
        });
    }
    if scene.entities.len() > MAX_SCENE_ENTITIES {
        return Err(IrError::EntityLimitExceeded {
            count: scene.entities.len(),
            max: MAX_SCENE_ENTITIES,
        });
    }
    for entity in &scene.entities {
        if entity.components.len() > MAX_COMPONENTS_PER_ENTITY {
            return Err(IrError::ComponentLimitExceeded {
                entity_id: entity.id.clone(),
                count: entity.components.len(),
                max: MAX_COMPONENTS_PER_ENTITY,
            });
        }
    }
    Ok(())
}
