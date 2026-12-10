//! `schemars`-driven Schema Inspector bindings, Modular Kit catalog, and deterministic
//! 256-entry Palette LUT browser for `owo ui engine`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::bus::EditorCommand;
use crate::error::EditorError;
use crate::ir::{
    ComponentIr, EntityIr, IrFixedVec3, IrWorldVec3, MAX_LOCAL_COORD_BITS, TransformIr,
};
use crate::validate::{check_identifier, is_safe_relative_asset_path};
use crate::viewport::{MAX_GIZMO_SCALE_BITS, MIN_GIZMO_SCALE_BITS};

/// Canonical 256-entry palette length matching `owo-engine-render`'s 1D Palette LUT.
pub const PALETTE_LUT_LEN: usize = 256;
/// Maximum PS1/N64 modular prop triangle budget enforced per kit item.
pub const MAX_MODULAR_KIT_TRIS: u32 = 400;

/// Schema-reflected field value kind for the `owo ui engine` Inspector.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InspectorFieldKind {
    Bool { value: bool },
    Int64 { value: i64, min: i64, max: i64 },
    Int32 { value: i32, min: i32, max: i32 },
    Uint32 { value: u32, min: u32, max: u32 },
    Uint16 { value: u16, min: u16, max: u16 },
    Uint8 { value: u8, min: u8, max: u8 },
    AssetPath { value: String },
    Text { value: String },
}

/// Single reflected inspector field bound to a canonical property path on an [`EntityIr`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InspectorField {
    pub path: String,
    pub label: String,
    pub schema_type: String,
    pub read_only: bool,
    pub value: InspectorFieldKind,
}

/// Reflected inspector view of an entity's transform and components.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityInspectorView {
    pub entity_id: String,
    pub schema_ref: String,
    pub fields: Vec<InspectorField>,
}

/// Typed mutation patch produced by editing a field in the Schema Inspector.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "patch", rename_all = "snake_case")]
pub enum InspectorPatch {
    SetEnabled { enabled: bool },
    SetPosition { position: IrWorldVec3 },
    SetYawBam { yaw_bam: u32 },
    SetScale { scale: IrFixedVec3 },
    SetComponent { key: String, component: ComponentIr },
    RemoveComponent { key: String },
}

/// Build a deterministic `schemars`-aligned inspector field view for `entity`.
pub fn inspect_entity(entity: &EntityIr) -> EntityInspectorView {
    let mut fields = Vec::new();
    fields.push(InspectorField {
        path: "id".to_string(),
        label: "Entity ID".to_string(),
        schema_type: "EntityIr.id".to_string(),
        read_only: true,
        value: InspectorFieldKind::Text {
            value: entity.id.clone(),
        },
    });
    fields.push(InspectorField {
        path: "enabled".to_string(),
        label: "Enabled".to_string(),
        schema_type: "EntityIr.enabled".to_string(),
        read_only: false,
        value: InspectorFieldKind::Bool {
            value: entity.enabled,
        },
    });

    let t = entity.transform;
    for (axis, bits) in [
        ("x", t.position.x_bits),
        ("y", t.position.y_bits),
        ("z", t.position.z_bits),
    ] {
        fields.push(InspectorField {
            path: format!("transform.position.{axis}_bits"),
            label: format!("Position {}", axis.to_ascii_uppercase()),
            schema_type: "IrWorldVec3".to_string(),
            read_only: false,
            value: InspectorFieldKind::Int64 {
                value: bits,
                min: -MAX_LOCAL_COORD_BITS,
                max: MAX_LOCAL_COORD_BITS,
            },
        });
    }

    fields.push(InspectorField {
        path: "transform.yaw_bam".to_string(),
        label: "Yaw (BAM u32)".to_string(),
        schema_type: "TransformIr.yaw_bam".to_string(),
        read_only: false,
        value: InspectorFieldKind::Uint32 {
            value: t.yaw_bam,
            min: 0,
            max: u32::MAX,
        },
    });

    for (axis, bits) in [
        ("x", t.scale.x_bits),
        ("y", t.scale.y_bits),
        ("z", t.scale.z_bits),
    ] {
        fields.push(InspectorField {
            path: format!("transform.scale.{axis}_bits"),
            label: format!("Scale {}", axis.to_ascii_uppercase()),
            schema_type: "IrFixedVec3".to_string(),
            read_only: false,
            value: InspectorFieldKind::Int32 {
                value: bits,
                min: MIN_GIZMO_SCALE_BITS,
                max: MAX_GIZMO_SCALE_BITS,
            },
        });
    }

    for (key, comp) in &entity.components {
        match comp {
            ComponentIr::MeshRef {
                asset_path,
                palette_index,
                cast_shadow,
            } => {
                fields.push(InspectorField {
                    path: format!("components.{key}.asset_path"),
                    label: format!("{key}: Mesh Asset"),
                    schema_type: "ComponentIr::MeshRef.asset_path".to_string(),
                    read_only: false,
                    value: InspectorFieldKind::AssetPath {
                        value: asset_path.clone(),
                    },
                });
                fields.push(InspectorField {
                    path: format!("components.{key}.palette_index"),
                    label: format!("{key}: Palette LUT Index"),
                    schema_type: "ComponentIr::MeshRef.palette_index".to_string(),
                    read_only: false,
                    value: InspectorFieldKind::Uint8 {
                        value: *palette_index,
                        min: 0,
                        max: u8::MAX,
                    },
                });
                fields.push(InspectorField {
                    path: format!("components.{key}.cast_shadow"),
                    label: format!("{key}: Cast Shadow"),
                    schema_type: "ComponentIr::MeshRef.cast_shadow".to_string(),
                    read_only: false,
                    value: InspectorFieldKind::Bool {
                        value: *cast_shadow,
                    },
                });
            }
            ComponentIr::ScriptRef {
                script_path,
                entry_hook,
            } => {
                fields.push(InspectorField {
                    path: format!("components.{key}.script_path"),
                    label: format!("{key}: Rhai Script"),
                    schema_type: "ComponentIr::ScriptRef.script_path".to_string(),
                    read_only: false,
                    value: InspectorFieldKind::AssetPath {
                        value: script_path.clone(),
                    },
                });
                fields.push(InspectorField {
                    path: format!("components.{key}.entry_hook"),
                    label: format!("{key}: Entry Hook"),
                    schema_type: "ComponentIr::ScriptRef.entry_hook".to_string(),
                    read_only: false,
                    value: InspectorFieldKind::Text {
                        value: entry_hook.clone(),
                    },
                });
            }
            ComponentIr::Collider {
                is_static,
                surface_tag,
                half_extents,
            } => {
                fields.push(InspectorField {
                    path: format!("components.{key}.is_static"),
                    label: format!("{key}: Static Collider"),
                    schema_type: "ComponentIr::Collider.is_static".to_string(),
                    read_only: false,
                    value: InspectorFieldKind::Bool { value: *is_static },
                });
                fields.push(InspectorField {
                    path: format!("components.{key}.surface_tag"),
                    label: format!("{key}: Surface Tag"),
                    schema_type: "ComponentIr::Collider.surface_tag".to_string(),
                    read_only: false,
                    value: InspectorFieldKind::Uint16 {
                        value: *surface_tag,
                        min: 0,
                        max: u16::MAX,
                    },
                });
                for (axis, bits) in [
                    ("x", half_extents.x_bits),
                    ("y", half_extents.y_bits),
                    ("z", half_extents.z_bits),
                ] {
                    fields.push(InspectorField {
                        path: format!("components.{key}.half_extents.{axis}_bits"),
                        label: format!("{key}: Half Extent {}", axis.to_ascii_uppercase()),
                        schema_type: "ComponentIr::Collider.half_extents".to_string(),
                        read_only: false,
                        value: InspectorFieldKind::Int32 {
                            value: bits,
                            min: 1,
                            max: MAX_GIZMO_SCALE_BITS,
                        },
                    });
                }
            }
            ComponentIr::Trigger {
                event_name,
                half_extents,
            } => {
                fields.push(InspectorField {
                    path: format!("components.{key}.event_name"),
                    label: format!("{key}: Trigger Event"),
                    schema_type: "ComponentIr::Trigger.event_name".to_string(),
                    read_only: false,
                    value: InspectorFieldKind::Text {
                        value: event_name.clone(),
                    },
                });
                for (axis, bits) in [
                    ("x", half_extents.x_bits),
                    ("y", half_extents.y_bits),
                    ("z", half_extents.z_bits),
                ] {
                    fields.push(InspectorField {
                        path: format!("components.{key}.half_extents.{axis}_bits"),
                        label: format!("{key}: Trigger Extent {}", axis.to_ascii_uppercase()),
                        schema_type: "ComponentIr::Trigger.half_extents".to_string(),
                        read_only: false,
                        value: InspectorFieldKind::Int32 {
                            value: bits,
                            min: 1,
                            max: MAX_GIZMO_SCALE_BITS,
                        },
                    });
                }
            }
            ComponentIr::Tag { value } => {
                fields.push(InspectorField {
                    path: format!("components.{key}.value"),
                    label: format!("{key}: Tag"),
                    schema_type: "ComponentIr::Tag.value".to_string(),
                    read_only: false,
                    value: InspectorFieldKind::Text {
                        value: value.clone(),
                    },
                });
            }
        }
    }

    EntityInspectorView {
        entity_id: entity.id.clone(),
        schema_ref: "#/definitions/EntityIr".to_string(),
        fields,
    }
}

/// Validate an [`InspectorPatch`] against `entity` and emit a canonical [`EditorCommand`].
pub fn build_inspector_command(
    entity: &EntityIr,
    patch: InspectorPatch,
) -> Result<EditorCommand, EditorError> {
    match patch {
        InspectorPatch::SetEnabled { enabled } => Ok(EditorCommand::SetEntityEnabled {
            id: entity.id.clone(),
            enabled,
        }),
        InspectorPatch::SetPosition { position } => {
            for (axis, bits) in [
                ("x", position.x_bits),
                ("y", position.y_bits),
                ("z", position.z_bits),
            ] {
                if !(-MAX_LOCAL_COORD_BITS..=MAX_LOCAL_COORD_BITS).contains(&bits) {
                    return Err(EditorError::CoordOutOfBounds {
                        entity_id: entity.id.clone(),
                        axis,
                        raw_bits: bits,
                        max_abs_bits: MAX_LOCAL_COORD_BITS,
                    });
                }
            }
            let mut transform = entity.transform;
            transform.position = position;
            Ok(EditorCommand::SetTransform {
                id: entity.id.clone(),
                transform,
            })
        }
        InspectorPatch::SetYawBam { yaw_bam } => {
            let mut transform = entity.transform;
            transform.yaw_bam = yaw_bam;
            Ok(EditorCommand::SetTransform {
                id: entity.id.clone(),
                transform,
            })
        }
        InspectorPatch::SetScale { scale } => {
            let clamped = IrFixedVec3::from_bits(
                scale
                    .x_bits
                    .clamp(MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS),
                scale
                    .y_bits
                    .clamp(MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS),
                scale
                    .z_bits
                    .clamp(MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS),
            );
            let mut transform = entity.transform;
            transform.scale = clamped;
            Ok(EditorCommand::SetTransform {
                id: entity.id.clone(),
                transform,
            })
        }
        InspectorPatch::SetComponent { key, component } => {
            if let Err(reason) = check_identifier(&key) {
                return Err(EditorError::InvalidComponentKey { key, reason });
            }
            match &component {
                ComponentIr::MeshRef { asset_path, .. }
                    if !is_safe_relative_asset_path(asset_path) =>
                {
                    return Err(EditorError::InvalidComponentKey {
                        key,
                        reason: "mesh asset_path failed relative path guard",
                    });
                }
                ComponentIr::ScriptRef {
                    script_path,
                    entry_hook,
                } => {
                    if !is_safe_relative_asset_path(script_path) {
                        return Err(EditorError::InvalidComponentKey {
                            key,
                            reason: "script_path failed relative path guard",
                        });
                    }
                    if let Err(reason) = check_identifier(entry_hook) {
                        return Err(EditorError::InvalidComponentKey { key, reason });
                    }
                }
                ComponentIr::Collider { half_extents, .. } => {
                    validate_half_extents(&key, *half_extents)?;
                }
                ComponentIr::Trigger {
                    event_name,
                    half_extents,
                } => {
                    if let Err(reason) = check_identifier(event_name) {
                        return Err(EditorError::InvalidComponentKey { key, reason });
                    }
                    validate_half_extents(&key, *half_extents)?;
                }
                _ => {}
            }
            Ok(EditorCommand::SetComponent {
                id: entity.id.clone(),
                key,
                component,
            })
        }
        InspectorPatch::RemoveComponent { key } => {
            if !entity.components.contains_key(&key) {
                return Err(EditorError::ComponentNotFound {
                    entity_id: entity.id.clone(),
                    key,
                });
            }
            Ok(EditorCommand::RemoveComponent {
                id: entity.id.clone(),
                key,
            })
        }
    }
}

/// Canonical 5 engine palette LUT presets matching `owo-engine-daemon` `PALETTE_THEMES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PalettePreset {
    Canyon,
    Dunes,
    Alpine,
    Glacier,
    Retro,
}

impl PalettePreset {
    pub const ALL: [Self; 5] = [
        Self::Canyon,
        Self::Dunes,
        Self::Alpine,
        Self::Glacier,
        Self::Retro,
    ];
}

fn validate_half_extents(key: &str, h: IrFixedVec3) -> Result<(), EditorError> {
    for bits in [h.x_bits, h.y_bits, h.z_bits] {
        if !(1..=MAX_GIZMO_SCALE_BITS).contains(&bits) {
            return Err(EditorError::InvalidComponentKey {
                key: key.to_string(),
                reason: "half_extents must be in 1..=MAX_GIZMO_SCALE_BITS",
            });
        }
    }
    Ok(())
}

/// Single RGB color entry in the 256-entry 1D Palette LUT.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PaletteEntry {
    pub index: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Deterministic 256-entry Palette LUT with `blake3` digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Palette256 {
    pub preset: PalettePreset,
    pub entries: Vec<PaletteEntry>,
    pub digest_hex: String,
}

/// Generate a deterministic 256-entry RGB Palette LUT using pure integer math (zero floats).
pub fn generate_palette_256(preset: PalettePreset) -> Palette256 {
    // 16 ramp anchor pairs (dark, light) per preset; 16 ramps * 16 shades = 256 entries.
    let (base_r, base_g, base_b, accent_r, accent_g, accent_b): (u16, u16, u16, u16, u16, u16) =
        match preset {
            PalettePreset::Canyon => (48, 22, 16, 228, 122, 68),
            PalettePreset::Dunes => (58, 44, 24, 242, 206, 132),
            PalettePreset::Alpine => (20, 42, 26, 138, 198, 118),
            PalettePreset::Glacier => (22, 38, 58, 196, 232, 250),
            PalettePreset::Retro => (28, 24, 44, 236, 184, 96),
        };

    let mut entries = Vec::with_capacity(PALETTE_LUT_LEN);
    let mut raw_bytes = Vec::with_capacity(PALETTE_LUT_LEN * 3);

    for idx in 0..PALETTE_LUT_LEN {
        let ramp = u16::try_from(idx / 16).unwrap_or(15);
        let shade = u16::try_from(idx % 16).unwrap_or(15);

        // Integer bilinear interpolation across ramp and shade.
        let r = interp_u8(base_r, accent_r, ramp, shade, 0);
        let g = interp_u8(base_g, accent_g, ramp, shade, 5);
        let b = interp_u8(base_b, accent_b, ramp, shade, 11);

        let index = u8::try_from(idx).unwrap_or(u8::MAX);
        entries.push(PaletteEntry { index, r, g, b });
        raw_bytes.push(r);
        raw_bytes.push(g);
        raw_bytes.push(b);
    }

    let digest_hex = blake3::hash(&raw_bytes).to_hex().to_string();
    Palette256 {
        preset,
        entries,
        digest_hex,
    }
}

fn interp_u8(base: u16, accent: u16, ramp: u16, shade: u16, phase: u16) -> u8 {
    let ramp_shift = ((ramp + phase) % 16) * 4;
    let lo = base.saturating_add(ramp_shift).min(220);
    let hi = accent.saturating_add(ramp_shift / 2).min(255);
    let blended = if hi >= lo {
        lo + ((hi - lo) * shade) / 15
    } else {
        lo - ((lo - hi) * shade) / 15
    };
    u8::try_from(blended.min(255)).unwrap_or(255)
}

/// Low-poly Modular Kit catalog item respecting PS1/N64 prop triangle budgets (`<= 400` tris).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModularKitItem {
    pub id: String,
    pub label: String,
    pub biome: String,
    pub asset_path: String,
    pub tri_count: u32,
    pub default_palette_index: u8,
    pub half_extents: IrFixedVec3,
    pub is_static: bool,
    pub surface_tag: u16,
}

impl ModularKitItem {
    /// Convert this modular kit item into a spawnable [`EditorCommand::SpawnEntity`] at `position`.
    pub fn to_spawn_command(
        &self,
        entity_id: impl Into<String>,
        position: IrWorldVec3,
    ) -> EditorCommand {
        let mut components = BTreeMap::new();
        components.insert(
            "mesh".to_string(),
            ComponentIr::MeshRef {
                asset_path: self.asset_path.clone(),
                palette_index: self.default_palette_index,
                cast_shadow: true,
            },
        );
        components.insert(
            "collider".to_string(),
            ComponentIr::Collider {
                is_static: self.is_static,
                surface_tag: self.surface_tag,
                half_extents: self.half_extents,
            },
        );
        components.insert(
            "biome".to_string(),
            ComponentIr::Tag {
                value: self.biome.clone(),
            },
        );

        EditorCommand::SpawnEntity {
            entity: EntityIr {
                id: entity_id.into(),
                enabled: true,
                transform: TransformIr {
                    yaw_bam: 0,
                    position,
                    scale: IrFixedVec3::one(),
                },
                components,
            },
        }
    }
}

/// Curated PS1/N64 low-poly Modular Kit catalog for the 4 SxS dogfood biomes + primitives.
pub fn default_modular_kit() -> Vec<ModularKitItem> {
    vec![
        ModularKitItem {
            id: "kit_box".into(),
            label: "Crate Block".into(),
            biome: "retro".into(),
            asset_path: "meshes/kit_box.glb".into(),
            tri_count: 12,
            default_palette_index: 24,
            half_extents: IrFixedVec3::from_ints(1, 1, 1),
            is_static: true,
            surface_tag: 1,
        },
        ModularKitItem {
            id: "kit_ramp".into(),
            label: "Stunt Ramp".into(),
            biome: "dunes".into(),
            asset_path: "meshes/kit_ramp.glb".into(),
            tri_count: 48,
            default_palette_index: 72,
            half_extents: IrFixedVec3::from_ints(3, 1, 4),
            is_static: true,
            surface_tag: 2,
        },
        ModularKitItem {
            id: "kit_canyon_arch".into(),
            label: "Red-Rock Arch".into(),
            biome: "canyon".into(),
            asset_path: "meshes/kit_canyon_arch.glb".into(),
            tri_count: 280,
            default_palette_index: 40,
            half_extents: IrFixedVec3::from_ints(6, 4, 2),
            is_static: true,
            surface_tag: 3,
        },
        ModularKitItem {
            id: "kit_pine_prop".into(),
            label: "Alpine Pine".into(),
            biome: "alpine".into(),
            asset_path: "meshes/kit_pine_prop.glb".into(),
            tri_count: 164,
            default_palette_index: 120,
            half_extents: IrFixedVec3::from_ints(1, 4, 1),
            is_static: true,
            surface_tag: 4,
        },
        ModularKitItem {
            id: "kit_glacier_bridge".into(),
            label: "Glacier Bridge".into(),
            biome: "glacier".into(),
            asset_path: "meshes/kit_glacier_bridge.glb".into(),
            tri_count: 220,
            default_palette_index: 196,
            half_extents: IrFixedVec3::from_ints(4, 1, 6),
            is_static: true,
            surface_tag: 5,
        },
        ModularKitItem {
            id: "kit_pillar".into(),
            label: "Stone Pillar".into(),
            biome: "canyon".into(),
            asset_path: "meshes/kit_pillar.glb".into(),
            tri_count: 96,
            default_palette_index: 56,
            half_extents: IrFixedVec3::from_ints(1, 5, 1),
            is_static: true,
            surface_tag: 3,
        },
    ]
}
