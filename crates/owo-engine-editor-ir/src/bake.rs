//! Byte-reproducible live bake from [`SceneIr`] into a `#[repr(C)]` runtime [`BakedWorld`].

use bytemuck::{Pod, Zeroable};
use owo_engine_sim::{Pool, SimHeader, World, impl_pool_pod};

use crate::error::BakeError;
use crate::ir::{ComponentIr, MAX_LOCAL_COORD_BITS, MAX_SCENE_ENTITIES, SceneIr};
use crate::validate::{ValidationContext, level_validate};

/// Fixed entity pool capacity of [`BakedWorld`].
pub const MAX_BAKED_ENTITIES: usize = MAX_SCENE_ENTITIES;

pub const ENTITY_FLAG_ENABLED: u32 = 1 << 0;
pub const ENTITY_FLAG_HAS_MESH: u32 = 1 << 1;
pub const ENTITY_FLAG_HAS_SCRIPT: u32 = 1 << 2;
pub const ENTITY_FLAG_HAS_COLLIDER: u32 = 1 << 3;
pub const ENTITY_FLAG_COLLIDER_STATIC: u32 = 1 << 4;
pub const ENTITY_FLAG_HAS_TRIGGER: u32 = 1 << 5;

const MAP_HASH_DOMAIN: &[u8] = b"owo-engine-editor-ir/map-hash/v1";
const ENTITY_ID_DOMAIN: &[u8] = b"owo-engine-editor-ir/entity-id/v1";
const ASSET_PATH_DOMAIN: &[u8] = b"owo-engine-editor-ir/asset-path/v1";

/// `#[repr(C)]` zero-padding POD entity baked into [`BakedWorld`].
///
/// Layout: `152` bytes, `align == 8`, zero padding.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct BakedEntity {
    pub id_hash: [u8; 32],
    pub pos_x: i64,
    pub pos_y: i64,
    pub pos_z: i64,
    pub scale_x: i32,
    pub scale_y: i32,
    pub scale_z: i32,
    pub yaw_bam: u32,
    pub mesh_hash: [u8; 32],
    pub script_hash: [u8; 32],
    pub collider_half_extents: [i32; 3],
    pub flags: u32,
}

impl_pool_pod!(BakedEntity);

const _: () = {
    assert!(core::mem::size_of::<BakedEntity>() == 152);
    assert!(core::mem::align_of::<BakedEntity>() == 8);
};

/// Canonical deterministic input for stepping [`BakedWorld`] via `SimDriver`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct BakedInput {
    pub move_x: i32,
    pub move_z: i32,
    pub input_ref_yaw: u32,
    pub buttons: u32,
}

/// Concrete `#[repr(C)]` POD runtime [`World`] produced by [`bake_scene`].
///
/// Places [`SimHeader`] at byte offset `0` and stores baked entities in a deterministic
/// fixed-capacity [`Pool<BakedEntity, MAX_BAKED_ENTITIES>`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct BakedWorld {
    pub header: SimHeader,
    pub entity_count: u32,
    pub active_count: u32,
    pub entities: Pool<BakedEntity, MAX_BAKED_ENTITIES>,
}

impl World for BakedWorld {
    type Input = BakedInput;

    #[inline]
    fn header(&self) -> &SimHeader {
        &self.header
    }

    #[inline]
    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.header.tick_count = self.header.tick_count.wrapping_add(1);
        let dx = i64::from(input.move_x);
        let dz = i64::from(input.move_z);
        if dx == 0 && dz == 0 {
            return;
        }
        let mut active = 0u32;
        for (_, entity) in self.entities.iter_mut() {
            if entity.flags & ENTITY_FLAG_ENABLED != 0 {
                active = active.saturating_add(1);
                if entity.flags & ENTITY_FLAG_COLLIDER_STATIC == 0 {
                    entity.pos_x = entity
                        .pos_x
                        .saturating_add(dx)
                        .clamp(-MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS);
                    entity.pos_z = entity
                        .pos_z
                        .saturating_add(dz)
                        .clamp(-MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS);
                }
            }
        }
        self.active_count = active;
    }
}

/// Output of [`bake_scene`]: runtime [`BakedWorld`] paired with deterministic `blake3` hashes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BakedScene {
    pub world: BakedWorld,
    pub map_hash: [u8; 32],
    pub world_hash: [u8; 32],
    pub entity_count: u32,
}

fn domain_hash(domain: &[u8], payload: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(&(payload.len() as u64).to_le_bytes());
    hasher.update(payload);
    *hasher.finalize().as_bytes()
}

/// Validate and live-bake a [`SceneIr`] into a byte-reproducible runtime [`BakedWorld`].
///
/// Entities are sorted canonically by UTF-8 `id` prior to hashing and pool allocation so
/// declaration order in `.ron` or `.toml` never alters the baked `World` bytes.
pub fn bake_scene(scene: &SceneIr, ctx: &ValidationContext) -> Result<BakedScene, BakeError> {
    let report = level_validate(scene, ctx);
    if !report.is_ok() {
        return Err(BakeError::ValidationFailed(report));
    }

    let canonical = scene.canonicalized();
    let mut baked_entities = Vec::with_capacity(canonical.entities.len());
    let mut active_count = 0u32;

    let mut map_hasher = blake3::Hasher::new();
    map_hasher.update(MAP_HASH_DOMAIN);
    map_hasher.update(&canonical.schema_version.to_le_bytes());
    map_hasher.update(&(canonical.name.len() as u64).to_le_bytes());
    map_hasher.update(canonical.name.as_bytes());
    map_hasher.update(&canonical.world_seed.to_le_bytes());
    map_hasher.update(&(canonical.entities.len() as u32).to_le_bytes());

    for entity in &canonical.entities {
        let mut flags = if entity.enabled {
            active_count = active_count.saturating_add(1);
            ENTITY_FLAG_ENABLED
        } else {
            0
        };
        let mut mesh_hash = [0u8; 32];
        let mut script_hash = [0u8; 32];
        let mut collider_half_extents = [0i32; 3];

        // BTreeMap guarantees deterministic iteration order over components.
        for (key, component) in &entity.components {
            map_hasher.update(&(key.len() as u32).to_le_bytes());
            map_hasher.update(key.as_bytes());
            match component {
                ComponentIr::MeshRef {
                    asset_path,
                    palette_index,
                    cast_shadow,
                } => {
                    flags |= ENTITY_FLAG_HAS_MESH;
                    mesh_hash = domain_hash(ASSET_PATH_DOMAIN, asset_path.as_bytes());
                    map_hasher.update(b"mesh");
                    map_hasher.update(&mesh_hash);
                    map_hasher.update(&[*palette_index, u8::from(*cast_shadow)]);
                }
                ComponentIr::ScriptRef {
                    script_path,
                    entry_hook,
                } => {
                    flags |= ENTITY_FLAG_HAS_SCRIPT;
                    script_hash = domain_hash(ASSET_PATH_DOMAIN, script_path.as_bytes());
                    map_hasher.update(b"script");
                    map_hasher.update(&script_hash);
                    map_hasher.update(&(entry_hook.len() as u32).to_le_bytes());
                    map_hasher.update(entry_hook.as_bytes());
                }
                ComponentIr::Collider {
                    is_static,
                    surface_tag,
                    half_extents,
                } => {
                    flags |= ENTITY_FLAG_HAS_COLLIDER;
                    if *is_static {
                        flags |= ENTITY_FLAG_COLLIDER_STATIC;
                    }
                    collider_half_extents = [
                        half_extents.x_bits,
                        half_extents.y_bits,
                        half_extents.z_bits,
                    ];
                    map_hasher.update(b"collider");
                    map_hasher.update(&[u8::from(*is_static)]);
                    map_hasher.update(&surface_tag.to_le_bytes());
                    for bits in collider_half_extents {
                        map_hasher.update(&bits.to_le_bytes());
                    }
                }
                ComponentIr::Trigger {
                    event_name,
                    half_extents,
                } => {
                    flags |= ENTITY_FLAG_HAS_TRIGGER;
                    map_hasher.update(b"trigger");
                    map_hasher.update(&(event_name.len() as u32).to_le_bytes());
                    map_hasher.update(event_name.as_bytes());
                    for bits in [
                        half_extents.x_bits,
                        half_extents.y_bits,
                        half_extents.z_bits,
                    ] {
                        map_hasher.update(&bits.to_le_bytes());
                    }
                }
                ComponentIr::Tag { value } => {
                    map_hasher.update(b"tag");
                    map_hasher.update(&(value.len() as u32).to_le_bytes());
                    map_hasher.update(value.as_bytes());
                }
            }
        }

        let baked = BakedEntity {
            id_hash: domain_hash(ENTITY_ID_DOMAIN, entity.id.as_bytes()),
            pos_x: entity.transform.position.x_bits,
            pos_y: entity.transform.position.y_bits,
            pos_z: entity.transform.position.z_bits,
            scale_x: entity.transform.scale.x_bits,
            scale_y: entity.transform.scale.y_bits,
            scale_z: entity.transform.scale.z_bits,
            yaw_bam: entity.transform.yaw_bam,
            mesh_hash,
            script_hash,
            collider_half_extents,
            flags,
        };
        map_hasher.update(bytemuck::bytes_of(&baked));
        baked_entities.push(baked);
    }

    let map_hash = *map_hasher.finalize().as_bytes();
    let entity_count = u32::try_from(baked_entities.len()).unwrap_or(u32::MAX);

    let mut world = BakedWorld {
        header: SimHeader::new(canonical.world_seed_u64(), map_hash),
        entity_count,
        active_count,
        entities: Pool::new(),
    };
    for entity in baked_entities {
        world
            .entities
            .alloc(entity)
            .map_err(|_| BakeError::PoolExhausted {
                capacity: MAX_BAKED_ENTITIES,
            })?;
    }

    let world_hash = world.state_hash();
    Ok(BakedScene {
        world,
        map_hash,
        world_hash,
        entity_count,
    })
}
