//! Tier 2 (Integration), Tier 3 (Sim), and Tier 4 (Agent Fuzzing) 4-tier verification
//! (`RULE-030`) for `GAME-03`:
//! - All 4 streaming biomes (`Red-Rock Canyon`, `Desert Dunes`, `Alpine Mud & Forest`,
//!   `Glacier Ridge`) + procedural Hero SxS + Climb/Jump/Race modular kits passing `RNDR-01`
//!   baker gates and byte-reproducible re-bake.
//! - Seamless chunk streaming across all 4 biome transitions within `64–256 MiB` LRU budget
//!   with zero `SIM` hash delta.
//! - Fuzzing rapid cross-biome teleports and chunk fetch faults with placeholder fallback and
//!   zero visual/sim crashes.

#![cfg(not(target_arch = "wasm32"))]

use std::collections::{BTreeMap, BTreeSet};

use owo_engine_asset::{
    ChunkFetcher, ChunkId, ChunkRenderState, FetchError, FetchPoll, GpuUploadError, GpuUploadSink,
    LpakArchive, MAX_LRU_BUDGET_BYTES, MIN_LRU_BUDGET_BYTES, MeshClass, PALETTE_ENTRIES, PackKind,
    TextureFilter, UploadSlice, is_valid_local_coord_bits,
};
use owo_engine_math::{Angle, FxQuat, WorldCoord, WorldVec3};
use owo_engine_render::PaletteLut;
use owo_engine_sim::{DualBroadphase, SxsConfig, World};
use sxs_presentation::{
    BIOME_TEXTURE_DIM, BiomeStreamer, SandboxBakeBundle, bake_four_biome_sandbox,
};
use sxs_sandbox::{
    BIOME_COUNT, BIOME_ZONES, BiomeId, DEFAULT_SPAWN_Y, GAME_TOML_SOURCE, HERO_SXS_PARTS,
    MODULAR_KIT_CATALOG, SANDBOX_WORLD_SEED, SxsInput, SxsWorld, biome_palette, biome_zone,
    build_four_biome_bvh, parse_and_validate_game_toml,
};

// ---------------------------------------------------------------------------
// Deterministic mock ChunkFetcher & GpuUploadSink (zero network, zero randomness)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum FaultMode {
    None,
    Error(FetchError),
    Truncated,
    CorruptPayload,
}

struct MockBiomeFetcher {
    store: BTreeMap<ChunkId, Vec<u8>>,
    next_handle: u64,
    in_flight: BTreeMap<u64, (ChunkId, u8)>,
    delay_polls: u8,
    fault: FaultMode,
    started_count: u64,
    cancelled_count: u64,
    faulted_count: u64,
}

impl MockBiomeFetcher {
    fn from_bundle(bundle: &SandboxBakeBundle, delay_polls: u8) -> Self {
        let mut store = BTreeMap::new();
        for chunk in bundle.bake.chunks.values() {
            store.insert(ChunkId(chunk.content_hash), chunk.bytes.clone());
        }
        Self {
            store,
            next_handle: 1,
            in_flight: BTreeMap::new(),
            delay_polls,
            fault: FaultMode::None,
            started_count: 0,
            cancelled_count: 0,
            faulted_count: 0,
        }
    }
}

impl ChunkFetcher for MockBiomeFetcher {
    fn start_fetch(
        &mut self,
        chunk_id: ChunkId,
        _filename: &str,
    ) -> owo_engine_asset::ChunkRequestHandle {
        let h = self.next_handle;
        self.next_handle = self.next_handle.saturating_add(1);
        self.started_count = self.started_count.saturating_add(1);
        self.in_flight.insert(h, (chunk_id, self.delay_polls));
        owo_engine_asset::ChunkRequestHandle(h)
    }

    fn poll_fetch(&mut self, handle: owo_engine_asset::ChunkRequestHandle) -> FetchPoll {
        let Some((chunk_id, remaining)) = self.in_flight.get_mut(&handle.0) else {
            return FetchPoll::Failed(FetchError::Cancelled);
        };
        if *remaining > 0 {
            *remaining -= 1;
            return FetchPoll::Pending;
        }
        let id = *chunk_id;
        self.in_flight.remove(&handle.0);

        match self.fault {
            FaultMode::None => match self.store.get(&id) {
                Some(bytes) => FetchPoll::Ready(bytes.clone()),
                None => FetchPoll::Failed(FetchError::NotFound),
            },
            FaultMode::Error(err) => {
                self.faulted_count = self.faulted_count.saturating_add(1);
                FetchPoll::Failed(err)
            }
            FaultMode::Truncated => {
                self.faulted_count = self.faulted_count.saturating_add(1);
                FetchPoll::Ready(vec![b'L', b'P', b'A', b'K', 1, 0, 2, 0])
            }
            FaultMode::CorruptPayload => {
                self.faulted_count = self.faulted_count.saturating_add(1);
                let mut bytes = self.store.get(&id).cloned().unwrap_or_default();
                if let Some(last) = bytes.last_mut() {
                    *last ^= 0xFF;
                }
                FetchPoll::Ready(bytes)
            }
        }
    }

    fn cancel_fetch(&mut self, handle: owo_engine_asset::ChunkRequestHandle) {
        if self.in_flight.remove(&handle.0).is_some() {
            self.cancelled_count = self.cancelled_count.saturating_add(1);
        }
    }
}

#[derive(Default)]
struct MockGpuSink {
    committed: BTreeMap<ChunkId, usize>,
    evictions: u64,
    upload_calls: u64,
    fail_next_upload: Option<GpuUploadError>,
}

impl GpuUploadSink for MockGpuSink {
    fn upload_slice(&mut self, slice: UploadSlice<'_>) -> Result<u64, GpuUploadError> {
        self.upload_calls = self.upload_calls.saturating_add(1);
        if let Some(err) = self.fail_next_upload.take() {
            return Err(err);
        }
        if let UploadSlice::Commit {
            chunk_id,
            vram_bytes,
        } = slice
        {
            self.committed.insert(chunk_id, vram_bytes);
        }
        Ok(120) // 120 us per slice (well inside <= 2_000 us/frame budget)
    }

    fn evict_chunk(&mut self, chunk_id: ChunkId) {
        self.committed.remove(&chunk_id);
        self.evictions = self.evictions.saturating_add(1);
    }
}

// ---------------------------------------------------------------------------
// Tier 2 (Integration, 1-5 s): Bake all 4 biomes + Hero SxS + modular kits
// ---------------------------------------------------------------------------

#[test]
fn tier2_bake_all_four_biomes_and_kits_pass_rndr01_gates_and_rebake_identically() {
    let cfg = parse_and_validate_game_toml(GAME_TOML_SOURCE).expect("valid game.toml");
    let budgets = cfg.to_bake_budgets();

    let bundle_a = bake_four_biome_sandbox(&budgets).expect("first 4-biome bake must pass RNDR-01");
    let bundle_b =
        bake_four_biome_sandbox(&budgets).expect("second 4-biome bake must pass RNDR-01");

    // 1. Byte-reproducible re-bake gate across core.lpak and all 4 chunk_<blake3>.lpak packs.
    assert_eq!(bundle_a, bundle_b, "re-bake must be bit-for-bit identical");
    assert!(
        bundle_a.bake.core_bytes.len() as u64 <= budgets.max_core_pack_bytes,
        "core.lpak exceeded 2 MiB budget"
    );

    // 2. Hero SxS triangle gate (<= 3,000 tris across all instances).
    assert!(bundle_a.hero_report.aggregate_hero_tris > 0);
    assert!(
        bundle_a.hero_report.aggregate_hero_tris <= budgets.max_hero_tris,
        "Hero SxS aggregate tris ({}) exceeded max_hero_tris ({})",
        bundle_a.hero_report.aggregate_hero_tris,
        budgets.max_hero_tris
    );

    // 3. Verify core.lpak sections (SIM + base 256 Palette + Hero/Placeholder fallback RENDER).
    let core_archive = LpakArchive::parse(&bundle_a.bake.core_bytes).expect("parse core.lpak");
    assert_eq!(core_archive.pack_kind(), PackKind::Core);
    let sim = core_archive.decode_sim().expect("decode SIM");
    assert_eq!(sim.header.world_seed, SANDBOX_WORLD_SEED);
    assert_eq!(sim.triggers.len(), BIOME_COUNT);
    assert!(!sim.colliders.is_empty());

    let core_pal = core_archive
        .decode_palette()
        .expect("decode core palette")
        .expect("core palette present");
    assert_eq!(core_pal.entries.len(), PALETTE_ENTRIES);

    let core_render = core_archive
        .decode_render()
        .expect("decode core render")
        .expect("core fallback/hero meshes present");
    // 6 Hero SxS parts + 1 chunk_placeholder mesh.
    assert_eq!(core_render.meshes.len(), HERO_SXS_PARTS.len() + 1);
    for v in &core_render.vertices {
        for coord in v.pos {
            assert!(
                is_valid_local_coord_bits(coord),
                "core mesh vertex coordinate exceeded |coord| <= 16384"
            );
        }
    }

    // 4. Verify all 4 streaming biome chunk_<blake3>.lpak archives.
    assert_eq!(bundle_a.bake.chunks.len(), BIOME_COUNT);
    let mut seen_hashes = BTreeSet::new();
    for biome in BiomeId::ALL {
        let baked_chunk = bundle_a
            .bake
            .chunks
            .get(biome.slug())
            .expect("chunk for every biome");
        assert!(
            baked_chunk.filename.starts_with("chunk_") && baked_chunk.filename.ends_with(".lpak"),
            "invalid chunk filename: {}",
            baked_chunk.filename
        );
        assert_eq!(
            baked_chunk.filename.len(),
            "chunk_".len() + 64 + ".lpak".len()
        );
        assert!(
            seen_hashes.insert(baked_chunk.content_hash),
            "each biome chunk must have a unique blake3 content hash"
        );

        let chunk_archive = LpakArchive::parse(&baked_chunk.bytes).expect("parse biome chunk");
        assert_eq!(chunk_archive.pack_kind(), PackKind::Chunk);

        // Per-biome 256-entry 1D Palette LUT must round-trip cleanly.
        let pal = chunk_archive
            .decode_palette()
            .expect("decode biome palette")
            .expect("biome chunk must carry 1D palette LUT");
        assert_eq!(pal.entries, biome_palette(biome));

        // Render section: 1 terrain mesh + 3 modular kit props (Climb, Jump, Race).
        let render = chunk_archive
            .decode_render()
            .expect("decode biome render")
            .expect("biome chunk must carry RENDER section");
        let expected_props = MODULAR_KIT_CATALOG
            .iter()
            .filter(|p| p.biome == biome)
            .count();
        assert_eq!(render.meshes.len(), 1 + expected_props);

        let mut scene_tris: u32 = 0;
        for m in &render.meshes {
            let tris = m.index_count / 3;
            scene_tris = scene_tris.saturating_add(tris);
            let class = MeshClass::from_u16(m.mesh_class).expect("valid mesh class");
            budgets
                .validate_mesh_tris(biome.slug(), class, tris)
                .expect("baked mesh must pass RNDR-01 tri budget");
        }
        budgets
            .validate_scene_tris(scene_tris)
            .expect("biome chunk must pass scene tri budget");

        for v in &render.vertices {
            for coord in v.pos {
                assert!(
                    is_valid_local_coord_bits(coord),
                    "biome {} vertex exceeded |coord| <= 16384",
                    biome.slug()
                );
            }
        }

        // Verify all baked textures are 64x64 8-bit CLUT with Nearest filtering.
        assert!(!render.textures.is_empty());
        for tex in &render.textures {
            assert_eq!(u32::from(tex.width), BIOME_TEXTURE_DIM);
            assert_eq!(u32::from(tex.height), BIOME_TEXTURE_DIM);
            assert_eq!(tex.clut_bits, 8);
            assert_eq!(tex.filter, TextureFilter::Nearest as u8);
        }
        assert!(render.header.total_vram_bytes <= budgets.max_chunk_vram_bytes);
    }
}

// ---------------------------------------------------------------------------
// Tier 3 (Sim, 2-10 s): Seamless 4-biome streaming within 64-256 MiB LRU &
// zero SIM hash delta
// ---------------------------------------------------------------------------

#[test]
fn tier3_seamless_four_biome_streaming_within_lru_budget_and_zero_sim_hash_delta() {
    let cfg = parse_and_validate_game_toml(GAME_TOML_SOURCE).expect("valid game.toml");
    let bundle = bake_four_biome_sandbox(&cfg.to_bake_budgets()).expect("bake 4-biome sandbox");

    let mut streamer = BiomeStreamer::boot(&bundle.bake.core_bytes, bundle.biome_chunk_ids, &cfg)
        .expect("boot BiomeStreamer");
    assert_eq!(streamer.sim_hash(), bundle.bake.core_sim_hash);
    assert!(
        (MIN_LRU_BUDGET_BYTES..=MAX_LRU_BUDGET_BYTES).contains(&streamer.vram_budget_bytes()),
        "LRU budget must lie within 64..=256 MiB"
    );

    let bvh = build_four_biome_bvh();
    let bp = DualBroadphase::static_only(&bvh);
    let phys_cfg = SxsConfig::default();

    let mut baseline_world = SxsWorld::new(SANDBOX_WORLD_SEED, bundle.bake.core_sim_hash);
    let mut streamed_world = SxsWorld::new(SANDBOX_WORLD_SEED, bundle.bake.core_sim_hash);

    let mut fetcher = MockBiomeFetcher::from_bundle(&bundle, 1);
    let mut sink = MockGpuSink::default();

    let mut visited_resident_biomes = BTreeSet::new();
    let mut frame_us: u64 = 0;

    // Traverse all 4 biome zones sequentially while stepping physics + streaming every tick.
    for (zone_idx, zone) in BIOME_ZONES.iter().enumerate() {
        // Place both worlds cleanly at the entry of each biome zone to cover all 4 transitions
        // within a bounded 2-10 s sim test, then drive 45 ticks through each biome.
        if zone_idx > 0 {
            let entry_pos = WorldVec3::new(
                WorldCoord::ZERO,
                DEFAULT_SPAWN_Y,
                WorldCoord::from_int(zone.min_z + 16),
            );
            baseline_world = SxsWorld::at(
                SANDBOX_WORLD_SEED,
                bundle.bake.core_sim_hash,
                entry_pos,
                FxQuat::IDENTITY,
            );
            streamed_world = SxsWorld::at(
                SANDBOX_WORLD_SEED,
                bundle.bake.core_sim_hash,
                entry_pos,
                FxQuat::IDENTITY,
            );
        }

        for tick in 0_u64..45 {
            let input = SxsInput {
                throttle: 850,
                brake: 0,
                steer: if tick % 20 < 10 { 80 } else { -80 },
                handbrake: 0,
                input_ref_yaw: Angle::ZERO,
            };

            let _ = baseline_world.step_on_broadphase(&input, &phys_cfg, &bp, WorldVec3::ZERO);
            let _ = streamed_world.step_on_broadphase(&input, &phys_cfg, &bp, WorldVec3::ZERO);

            // Visual streaming reads strictly read-only chassis position.
            let cam_pos = streamed_world.chassis.position();
            let active = BiomeStreamer::active_biome(cam_pos);
            assert_eq!(active, zone.id);

            frame_us = frame_us.saturating_add(16_667);
            let _report = streamer.step_for_camera(cam_pos, frame_us, &mut fetcher, &mut sink);

            // Hard LRU budget invariant (64..=256 MiB).
            assert!(
                streamer.resident_vram_bytes() <= streamer.vram_budget_bytes(),
                "resident VRAM exceeded LRU budget"
            );

            // Hard visual-dressing isolation invariant: zero SIM hash delta.
            assert_eq!(
                streamed_world.state_hash(),
                baseline_world.state_hash(),
                "streaming perturbed SIM state hash in biome {:?} tick {tick}",
                zone.id
            );

            if matches!(
                streamer.biome_render_state(zone.id),
                ChunkRenderState::Resident(_)
            ) {
                visited_resident_biomes.insert(zone.id);
                assert_eq!(
                    *streamer.active_palette_for(zone.id),
                    PaletteLut::new(biome_palette(zone.id))
                );
            }
        }
    }

    assert_eq!(
        visited_resident_biomes.len(),
        BIOME_COUNT,
        "all 4 biomes must stream to Resident during traversal"
    );
    assert_eq!(streamer.resident_chunk_count(), BIOME_COUNT);
    assert!(sink.upload_calls > 0);
}

// ---------------------------------------------------------------------------
// Tier 4 (Agent Fuzzing): Rapid cross-biome teleports & chunk fetch faults
// ---------------------------------------------------------------------------

struct Xorshift64(u64);

impl Xorshift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[test]
fn tier4_fuzz_rapid_cross_biome_teleports_and_chunk_fetch_faults() {
    let cfg = parse_and_validate_game_toml(GAME_TOML_SOURCE).expect("valid game.toml");
    let bundle = bake_four_biome_sandbox(&cfg.to_bake_budgets()).expect("bake 4-biome sandbox");

    let mut streamer = BiomeStreamer::boot(&bundle.bake.core_bytes, bundle.biome_chunk_ids, &cfg)
        .expect("boot BiomeStreamer");

    let base_pal = PaletteLut::from_lpak_palette(
        streamer
            .core_bundle()
            .palette
            .as_ref()
            .expect("core base palette"),
    );

    let bvh = build_four_biome_bvh();
    let bp = DualBroadphase::static_only(&bvh);
    let phys_cfg = SxsConfig::default();

    let mut sim_ref = SxsWorld::new(SANDBOX_WORLD_SEED, bundle.bake.core_sim_hash);
    let mut sim_fuzzed = SxsWorld::new(SANDBOX_WORLD_SEED, bundle.bake.core_sim_hash);

    let mut fetcher = MockBiomeFetcher::from_bundle(&bundle, 2);
    let mut sink = MockGpuSink::default();
    let mut rng = Xorshift64(0xCAFE_BABE_0038_F00D);
    let mut now_us: u64 = 0;

    let mut placeholder_hits: u64 = 0;

    // Phase 1 (200 frames): rapid cross-biome teleports under hostile fetch & GPU upload faults.
    for frame in 0_u64..200 {
        let r = rng.next_u64();
        let target_biome = BiomeId::ALL[(r as usize) % BIOME_COUNT];
        let zone = biome_zone(target_biome);

        // Occasionally teleport far outside normal biome bounds as well.
        let cam_pos = if frame % 17 == 0 {
            let far_z = if r & 1 == 0 { -8_000 } else { 9_000 };
            WorldVec3::new(
                WorldCoord::from_int(far_z / 4),
                DEFAULT_SPAWN_Y,
                WorldCoord::from_int(far_z),
            )
        } else {
            let jitter_x = i32::try_from((r >> 8) % 160).unwrap_or(0) - 80;
            let jitter_z = i32::try_from((r >> 16) % 200).unwrap_or(0) - 100;
            WorldVec3::new(
                WorldCoord::from_int(zone.center_x + jitter_x),
                DEFAULT_SPAWN_Y,
                WorldCoord::from_int(zone.center_z + jitter_z),
            )
        };

        fetcher.fault = match frame % 6 {
            0 => FaultMode::Error(FetchError::Network),
            1 => FaultMode::Error(FetchError::Timeout),
            2 => FaultMode::Error(FetchError::NotFound),
            3 => FaultMode::Truncated,
            4 => FaultMode::CorruptPayload,
            _ => FaultMode::None,
        };
        if frame % 11 == 0 {
            sink.fail_next_upload = Some(GpuUploadError::OutOfMemory);
        }

        // Step SIM concurrently and verify zero hash drift despite chaotic streaming faults.
        let input = SxsInput {
            throttle: 600,
            brake: 0,
            steer: i16::try_from((r % 401) as i64 - 200).unwrap_or(0),
            handbrake: 0,
            input_ref_yaw: Angle::ZERO,
        };
        let _ = sim_ref.step_on_broadphase(&input, &phys_cfg, &bp, WorldVec3::ZERO);
        let _ = sim_fuzzed.step_on_broadphase(&input, &phys_cfg, &bp, WorldVec3::ZERO);
        assert_eq!(sim_fuzzed.state_hash(), sim_ref.state_hash());

        now_us = now_us.saturating_add(150_000); // advance beyond backoff windows
        let _report = streamer.step_for_camera(cam_pos, now_us, &mut fetcher, &mut sink);

        assert!(streamer.resident_vram_bytes() <= streamer.vram_budget_bytes());

        let active = BiomeStreamer::active_biome(cam_pos);
        match streamer.biome_render_state(active) {
            ChunkRenderState::Placeholder => {
                placeholder_hits = placeholder_hits.saturating_add(1);
                assert_eq!(
                    *streamer.active_palette_for(active),
                    base_pal,
                    "placeholder fallback must use core.lpak base 1D palette LUT"
                );
            }
            ChunkRenderState::Resident(render) => {
                assert!(!render.meshes.is_empty());
                assert_eq!(
                    *streamer.active_palette_for(active),
                    PaletteLut::new(biome_palette(active))
                );
            }
        }
    }

    assert!(
        fetcher.faulted_count > 0 && placeholder_hits > 0,
        "fuzz phase must exercise both fetch faults and placeholder fallback"
    );

    // Phase 2 (recovery): clear faults, reset any chunks held in FailedFallback after exceeding
    // max retries, and sweep across all 4 biomes to confirm clean recovery.
    fetcher.fault = FaultMode::None;
    fetcher.delay_polls = 0;
    sink.fail_next_upload = None;

    for biome in BiomeId::ALL {
        streamer.retry_biome(biome, &mut fetcher, &mut sink);
        let zone = biome_zone(biome);
        let cam_pos = WorldVec3::new(
            WorldCoord::from_int(zone.center_x),
            DEFAULT_SPAWN_Y,
            WorldCoord::from_int(zone.center_z),
        );
        for _ in 0..40 {
            now_us = now_us.saturating_add(1_000_000);
            let _ = streamer.step_for_camera(cam_pos, now_us, &mut fetcher, &mut sink);
            if matches!(
                streamer.biome_render_state(biome),
                ChunkRenderState::Resident(_)
            ) {
                break;
            }
        }
        assert!(
            matches!(
                streamer.biome_render_state(biome),
                ChunkRenderState::Resident(_)
            ),
            "biome {:?} failed to recover to Resident after faults cleared",
            biome
        );
    }
}
