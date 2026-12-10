//! Tier 1 (Unit) 4-tier verification tests (`RULE-030`) for `GAME-03`:
//! Biome manifest, 1D palette LUT bounds, modular kit & hero SxS metadata, and zero-float SIM bounds.

use std::collections::BTreeSet;

use owo_engine_asset::{
    DEFAULT_MAX_HERO_TRIS, DEFAULT_MAX_LOCAL_COORD, DEFAULT_MAX_PROP_TRIS, MeshClass,
    PALETTE_BYTES, PALETTE_ENTRIES,
};
use owo_engine_math::{WorldCoord, WorldVec3};
use owo_engine_sim::SurfaceTag;
use sxs_sandbox::{
    BIOME_COUNT, BIOME_ZONES, BiomeId, GAME_TOML_SOURCE, HERO_SXS_PARTS, KitCategory,
    MODULAR_KIT_CATALOG, base_sandbox_palette, biome_at_world_pos, biome_palette, biome_zone,
    build_four_biome_bvh, build_four_biome_sim_colliders, build_four_biome_triggers,
    hero_sxs_max_total_tris, parse_and_validate_game_toml, validate_palette_lut,
};

#[test]
fn tier1_biome_manifest_matches_game_toml_and_contiguous_bounds() {
    let cfg = parse_and_validate_game_toml(GAME_TOML_SOURCE).expect("valid game.toml");
    assert_eq!(cfg.game.biomes.len(), BIOME_COUNT);

    for (idx, slug) in cfg.game.biomes.iter().enumerate() {
        let biome = BiomeId::from_slug(slug).expect("every game.toml biome maps to BiomeId");
        assert_eq!(biome.index(), idx);
        assert_eq!(biome.slug(), slug.as_str());
        assert_eq!(BiomeId::from_u8(u8::try_from(idx).unwrap()), Some(biome));
    }

    // Verify contiguous Z seams and |coord| <= 16384 for every biome zone.
    let mut trigger_ids = BTreeSet::new();
    for pair in BIOME_ZONES.windows(2) {
        assert_eq!(
            pair[0].max_z, pair[1].min_z,
            "adjacent biome zones must meet seamlessly"
        );
    }
    for zone in &BIOME_ZONES {
        assert!(zone.min_x < zone.max_x);
        assert!(zone.min_z < zone.max_z);
        assert!(zone.min_x.abs() <= DEFAULT_MAX_LOCAL_COORD);
        assert!(zone.max_x.abs() <= DEFAULT_MAX_LOCAL_COORD);
        assert!(zone.min_z.abs() <= DEFAULT_MAX_LOCAL_COORD);
        assert!(zone.max_z.abs() <= DEFAULT_MAX_LOCAL_COORD);
        assert!(trigger_ids.insert(zone.trigger_id));

        let center = WorldVec3::new(
            WorldCoord::from_int(zone.center_x),
            WorldCoord::ZERO,
            WorldCoord::from_int(zone.center_z),
        );
        assert_eq!(biome_at_world_pos(center), zone.id);
    }
}

#[test]
fn tier1_palette_lut_bounds_and_biome_distinctness() {
    let base = base_sandbox_palette();
    assert_eq!(base.len(), PALETTE_ENTRIES);
    assert_eq!(core::mem::size_of_val(&base), PALETTE_BYTES);
    assert!(validate_palette_lut(&base));

    let palettes: Vec<[[u8; 4]; PALETTE_ENTRIES]> =
        BiomeId::ALL.into_iter().map(biome_palette).collect();

    for (i, pal) in palettes.iter().enumerate() {
        assert_eq!(pal.len(), PALETTE_ENTRIES);
        assert!(
            validate_palette_lut(pal),
            "biome {} palette LUT failed opacity/diversity check",
            BiomeId::ALL[i].display_name()
        );
        assert_ne!(
            pal, &base,
            "biome palette must be distinct from base palette"
        );
    }

    for i in 0..palettes.len() {
        for j in (i + 1)..palettes.len() {
            assert_ne!(
                palettes[i],
                palettes[j],
                "biomes {} and {} must have distinct 1D palette LUTs",
                BiomeId::ALL[i].slug(),
                BiomeId::ALL[j].slug()
            );
        }
    }
}

#[test]
fn tier1_modular_kit_and_hero_sxs_metadata_budgets() {
    let mut names = BTreeSet::new();
    for biome in BiomeId::ALL {
        let zone = biome_zone(biome);
        let mut categories = BTreeSet::new();
        for piece in MODULAR_KIT_CATALOG.iter().filter(|p| p.biome == biome) {
            assert!(
                names.insert(piece.name),
                "duplicate modular kit name {}",
                piece.name
            );
            assert_eq!(piece.mesh_class, MeshClass::Prop);
            assert!(
                piece.max_tris > 0 && piece.max_tris <= DEFAULT_MAX_PROP_TRIS,
                "{} exceeds prop tri budget",
                piece.name
            );
            assert!(
                piece.anchor_m[0] >= zone.min_x && piece.anchor_m[0] <= zone.max_x,
                "{} X anchor outside biome zone",
                piece.name
            );
            assert!(
                piece.anchor_m[2] >= zone.min_z && piece.anchor_m[2] <= zone.max_z,
                "{} Z anchor outside biome zone",
                piece.name
            );
            categories.insert(piece.category);
        }
        assert_eq!(
            categories,
            BTreeSet::from([KitCategory::Climb, KitCategory::Jump, KitCategory::Race]),
            "biome {} must include Climb, Jump, and Race modular kits",
            biome.slug()
        );
    }

    let mut hero_names = BTreeSet::new();
    for part in &HERO_SXS_PARTS {
        assert!(hero_names.insert(part.name));
        assert_eq!(part.mesh_class, MeshClass::Hero);
        assert!(part.instance_count > 0);
        assert!(part.max_tris_per_instance > 0);
    }
    let max_total = hero_sxs_max_total_tris();
    assert!(
        max_total <= DEFAULT_MAX_HERO_TRIS,
        "aggregate hero SxS max tris ({max_total}) exceeds RNDR-01 limit ({DEFAULT_MAX_HERO_TRIS})"
    );
}

#[test]
fn tier1_four_biome_sim_colliders_and_triggers_in_bounds() {
    let colliders = build_four_biome_sim_colliders();
    assert!(!colliders.is_empty());

    let mut surfaces = BTreeSet::new();
    for tri in &colliders {
        let sim_tri = tri
            .to_sim_triangle()
            .expect("SIM collider triangle must satisfy |coord| <= 16384 and valid surface tag");
        surfaces.insert(sim_tri.surface);
    }

    for expected in [
        SurfaceTag::Rock,
        SurfaceTag::Ground,
        SurfaceTag::Sand,
        SurfaceTag::Mud,
        SurfaceTag::Wood,
        SurfaceTag::Snow,
        SurfaceTag::Ice,
    ] {
        assert!(
            surfaces.contains(&expected),
            "4-biome SIM colliders missing surface {expected:?}"
        );
    }

    let triggers = build_four_biome_triggers();
    assert_eq!(triggers.len(), BIOME_COUNT);
    for t in &triggers {
        for axis in 0..3 {
            assert!(t.min[axis] < t.max[axis]);
        }
    }

    let bvh = build_four_biome_bvh();
    assert_eq!(bvh.triangles().len(), colliders.len());

    // Overflow-safety regression check on extreme i32 bounds.
    let _ = sxs_sandbox::biome_terrain_height(i32::MIN, i32::MIN);
    let _ = sxs_sandbox::biome_terrain_height(i32::MAX, i32::MAX);
}
