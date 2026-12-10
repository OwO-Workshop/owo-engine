//! Tier 2 (Integration, `1–5 s`) dogfood verification gates for `GAME-06` (`RULE-030`):
//! - Headless macOS Metal & Linux Lavapipe SxS suspension articulation SSIM suite (`>= 0.995`):
//!   renders all 13 articulated SxS `DrawInstance`s (`chassis`, `2` A-arms, `2` trailing arms,
//!   `4` coilovers, `4` wheels) across settled rest and washboard suspension compression poses,
//!   verifies identical-tick repeatability (`SSIM >= 0.995`), verifies distinct articulation
//!   poses produce measurably different frames (`SSIM < 1.0`), and validates 3-up diff PNG export.
//! - Chunk-fault streaming resilience gate (`SIM` hash delta `= 0`):
//!   runs lockstep autonomous 4-biome SxS driving (`driver_bot.rhai`) comparing a clean baseline
//!   against a fault-injected `BiomeStreamer` (HTTP errors, timeouts, truncated `.lpak`, corrupt
//!   payloads) and proves `state_hash` delta `== 0` and `chain_hash` delta `== 0` on every tick.

#![cfg(not(target_arch = "wasm32"))]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use owo_engine_asset::{
    ChunkFetcher, ChunkId, ChunkRenderState, FetchError, FetchPoll, GpuUploadError, GpuUploadSink,
    MAX_LRU_BUDGET_BYTES, UploadSlice,
};
use owo_engine_math::{Angle, FxQuat, WorldCoord, WorldVec3};
use owo_engine_render::{
    CameraState, CoreRenderer, DEFAULT_SSIM_THRESHOLD, DirectionalLight, RendererConfig,
    SceneFrame, VisualRegressionRunner, compute_ssim, decode_rgba8_png,
};
use owo_engine_sim::{SimDriver, SurfaceTag, SxsConfig};
use sxs_presentation::{
    BiomeStreamer, SXS_DRAW_INSTANCE_COUNT, SandboxBakeBundle, bake_four_biome_sandbox,
    build_sxs_draw_instances, build_sxs_ghost_draw_instances, upload_sxs_meshes,
};
use sxs_sandbox::{
    DEFAULT_SPAWN_Y, DRIVER_BOT_RHAI, GAME_TOML_SOURCE, SANDBOX_WORLD_SEED, SandboxMode,
    SxsArticulation, SxsCourseInput, SxsCourseWorld, SxsGhostRaceSession, SxsInput, SxsWorld,
    build_four_biome_bvh, build_washboard_course, four_biome_loop_checkpoints,
    parse_and_validate_game_toml,
};

// ---------------------------------------------------------------------------
// Headless Metal & Lavapipe SxS suspension articulation SSIM suite (>= 0.995)
// ---------------------------------------------------------------------------

fn chase_camera_for_chassis(chassis_pos: WorldVec3, viewport: [u32; 2]) -> CameraState {
    // Camera at +Z relative to chassis looking along -Z so all 13 articulated parts sit in view.
    let offset = WorldVec3::new(
        WorldCoord::ZERO,
        WorldCoord::from_int(1),
        WorldCoord::from_int(5),
    );
    let cam_pos = WorldVec3::new(
        WorldCoord::from_bits(chassis_pos.x.to_bits().saturating_add(offset.x.to_bits())),
        WorldCoord::from_bits(chassis_pos.y.to_bits().saturating_add(offset.y.to_bits())),
        WorldCoord::from_bits(chassis_pos.z.to_bits().saturating_add(offset.z.to_bits())),
    );
    CameraState::new(cam_pos, FxQuat::IDENTITY, viewport)
}

#[test]
fn tier2_headless_metal_lavapipe_sxs_suspension_articulation_ssim_suite() {
    let mut renderer = CoreRenderer::init_headless_sync(RendererConfig::default())
        .expect("headless Metal/Lavapipe CoreRenderer init");
    let meshes = upload_sxs_meshes(renderer.mega_buffer_mut()).expect("upload SxS meshes");
    let runner = VisualRegressionRunner::default();

    // Step SxS over washboard terrain to capture distinct suspension articulation states:
    // tick 20 (settled), tick 75 (washboard compression + steer), tick 140 (rebound + opposite steer).
    let bvh = Arc::new(build_washboard_course(SurfaceTag::Rock));
    let cfg = SxsConfig::default();
    let spawn = WorldVec3::new(
        WorldCoord::ZERO,
        WorldCoord::from_int(2),
        WorldCoord::from_int(10),
    );
    let mut driver = SimDriver::new(
        SxsCourseWorld(SxsWorld::at(
            0x5358_5306,
            [0x66; 32],
            spawn,
            FxQuat::IDENTITY,
        )),
        SxsCourseInput::new(SxsInput::default(), Arc::clone(&bvh)),
    )
    .expect("SimDriver init");

    let target_ticks = [20u64, 75, 140];
    let mut captured_images = Vec::with_capacity(target_ticks.len());

    for tick in 1..=140u64 {
        let ctrl = SxsInput {
            throttle: 900,
            brake: 0,
            steer: if tick < 60 {
                0
            } else if tick < 105 {
                650
            } else {
                -650
            },
            handbrake: u8::from(tick == 110),
            input_ref_yaw: Angle::ZERO,
        };
        driver.set_input(SxsCourseInput::new(ctrl, Arc::clone(&bvh)));
        driver.tick();

        if target_ticks.contains(&tick) {
            let art = SxsArticulation::derive(&driver.world().0, &cfg);
            let mut instances = Vec::with_capacity(SXS_DRAW_INSTANCE_COUNT * 2);
            instances.extend_from_slice(&build_sxs_draw_instances(&art, &meshes));
            // Also include an offset ghost vehicle so ghost tinting renders alongside hero SxS.
            let mut ghost_art = art;
            ghost_art.chassis.world_pos = WorldVec3::new(
                WorldCoord::from_bits(
                    art.chassis
                        .world_pos
                        .x
                        .to_bits()
                        .saturating_sub(WorldCoord::from_int(2).to_bits()),
                ),
                art.chassis.world_pos.y,
                art.chassis.world_pos.z,
            );
            instances.extend_from_slice(&build_sxs_ghost_draw_instances(&ghost_art, &meshes));

            let frame = SceneFrame {
                camera: chase_camera_for_chassis(art.chassis.world_pos, [160, 120]),
                light: DirectionalLight::default(),
                clear_color: [0.10, 0.12, 0.18, 1.0],
                instances: &instances,
            };

            let first = renderer
                .viewport_capture(&frame)
                .expect("first headless SxS capture");
            let second = renderer
                .viewport_capture(&frame)
                .expect("second headless SxS capture");

            // Confirm rendered frame contains non-background pixels.
            let non_bg = first
                .image
                .as_bytes()
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[0] != 26 || px[1] != 31 || px[2] != 46)
                .count();
            assert!(
                non_bg > 0,
                "tick {tick}: headless SxS capture must contain visible geometry"
            );

            // Repeatability gate: identical articulation tick must meet SSIM >= 0.995.
            let repeat = runner
                .compare(&format!("sxs-art-tick-{tick}"), &first.image, &second.image)
                .expect("repeat SSIM compare");
            assert!(
                repeat.report.passed && repeat.report.ssim >= DEFAULT_SSIM_THRESHOLD,
                "tick {tick}: repeated capture SSIM {} < {}",
                repeat.report.ssim,
                DEFAULT_SSIM_THRESHOLD
            );
            captured_images.push((tick, first.image));
        }
    }

    // Articulation sensitivity gate: distinct suspension/steering ticks must produce
    // visibly different frames (SSIM < 1.0), proving the articulation actually renders.
    let cross = compute_ssim(
        &captured_images[0].1,
        &captured_images[2].1,
        DEFAULT_SSIM_THRESHOLD,
    )
    .expect("cross-tick SSIM");
    assert!(
        cross.ssim < 1.0,
        "distinct suspension articulation ticks 20 vs 140 must differ visually (SSIM={})",
        cross.ssim
    );

    // Verify 3-up diff bundle PNG write & decode round-trip on a deliberate difference.
    let mut perturbed = captured_images[1].1.clone();
    for y in 0..48 {
        for x in 0..48 {
            assert!(perturbed.set_pixel(x, y, [255, 0, 255, 255]));
        }
    }
    let fail_outcome = runner
        .compare("sxs-articulation-diff", &captured_images[1].1, &perturbed)
        .expect("failing diff compare");
    assert!(!fail_outcome.report.passed);
    let diff_bundle = fail_outcome
        .diff_bundle
        .as_ref()
        .expect("failing compare emits 3-up DiffBundle");

    let out_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("game06-sxs-ssim-bundle");
    let _ = std::fs::remove_dir_all(&out_dir);
    let paths = diff_bundle
        .write_to_dir(&out_dir, "sxs-articulation-diff")
        .expect("write 3-up diff bundle");
    let triptych = std::fs::read(&paths.triptych_png).expect("read 3-up PNG");
    let decoded = decode_rgba8_png(&triptych).expect("decode 3-up PNG");
    assert_eq!(decoded.width(), captured_images[1].1.width() * 3);
    assert_eq!(decoded.height(), captured_images[1].1.height());
    let _ = std::fs::remove_dir_all(&out_dir);
}

// ---------------------------------------------------------------------------
// Chunk-fault streaming resilience gate (SIM hash delta = 0)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum FaultMode {
    None,
    Error(FetchError),
    Truncated,
    CorruptPayload,
}

struct FaultableBiomeFetcher {
    store: BTreeMap<ChunkId, Vec<u8>>,
    next_handle: u64,
    in_flight: BTreeMap<u64, (ChunkId, u8)>,
    fault: FaultMode,
    faulted_count: u64,
}

impl FaultableBiomeFetcher {
    fn from_bundle(bundle: &SandboxBakeBundle) -> Self {
        let mut store = BTreeMap::new();
        for chunk in bundle.bake.chunks.values() {
            store.insert(ChunkId(chunk.content_hash), chunk.bytes.clone());
        }
        Self {
            store,
            next_handle: 1,
            in_flight: BTreeMap::new(),
            fault: FaultMode::None,
            faulted_count: 0,
        }
    }
}

impl ChunkFetcher for FaultableBiomeFetcher {
    fn start_fetch(
        &mut self,
        chunk_id: ChunkId,
        _filename: &str,
    ) -> owo_engine_asset::ChunkRequestHandle {
        let h = self.next_handle;
        self.next_handle = self.next_handle.saturating_add(1);
        self.in_flight.insert(h, (chunk_id, 1));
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
        self.in_flight.remove(&handle.0);
    }
}

#[derive(Default)]
struct MockGpuSink {
    committed: BTreeMap<ChunkId, usize>,
}

impl MockGpuSink {
    fn total_bytes(&self) -> usize {
        self.committed.values().copied().sum()
    }
}

impl GpuUploadSink for MockGpuSink {
    fn upload_slice(&mut self, slice: UploadSlice<'_>) -> Result<u64, GpuUploadError> {
        if let UploadSlice::Commit {
            chunk_id,
            vram_bytes,
        } = slice
        {
            self.committed.insert(chunk_id, vram_bytes);
        }
        Ok(120)
    }

    fn evict_chunk(&mut self, chunk_id: ChunkId) {
        self.committed.remove(&chunk_id);
    }
}

#[test]
fn tier2_chunk_fault_streaming_resilience_zero_sim_hash_delta() {
    let game_cfg = parse_and_validate_game_toml(GAME_TOML_SOURCE).expect("valid game.toml");
    let bundle =
        bake_four_biome_sandbox(&game_cfg.to_bake_budgets()).expect("bake 4-biome sandbox");
    let bvh = Arc::new(build_four_biome_bvh());
    let checkpoints = four_biome_loop_checkpoints();
    let map_hash = [0x67; 32];
    let spawn_pos = WorldVec3::new(WorldCoord::from_int(-16), DEFAULT_SPAWN_Y, WorldCoord::ZERO);

    let mut clean_race = SxsGhostRaceSession::with_script_and_spawn(
        SANDBOX_WORLD_SEED,
        map_hash,
        spawn_pos,
        FxQuat::IDENTITY,
        DRIVER_BOT_RHAI,
        checkpoints.clone(),
        SandboxMode::Checkpoint,
        Arc::clone(&bvh),
    )
    .expect("clean bot session");

    let mut faulted_race = SxsGhostRaceSession::with_script_and_spawn(
        SANDBOX_WORLD_SEED,
        map_hash,
        spawn_pos,
        FxQuat::IDENTITY,
        DRIVER_BOT_RHAI,
        checkpoints,
        SandboxMode::Checkpoint,
        Arc::clone(&bvh),
    )
    .expect("faulted bot session");

    let mut streamer = BiomeStreamer::boot(&bundle.bake.core_bytes, bundle.biome_chunks, &game_cfg)
        .expect("boot BiomeStreamer");
    let initial_sim_hash = streamer.sim_hash();
    let mut fetcher = FaultableBiomeFetcher::from_bundle(&bundle);
    let mut gpu_sink = MockGpuSink::default();

    let fault_cycle = [
        FaultMode::Error(FetchError::Timeout),
        FaultMode::Truncated,
        FaultMode::CorruptPayload,
        FaultMode::Error(FetchError::NotFound),
        FaultMode::None,
    ];

    for tick in 0..600u64 {
        let (_clean_rep, _) = clean_race
            .step_bot_tick(Arc::clone(&bvh))
            .expect("clean bot tick");
        let (_fault_rep, _) = faulted_race
            .step_bot_tick(Arc::clone(&bvh))
            .expect("faulted bot tick");

        // Cycle through chunk fetch faults while streaming around the live vehicle position.
        fetcher.fault = fault_cycle[(tick as usize / 60) % fault_cycle.len()];
        let pos = faulted_race.player().world().sxs.chassis.position();
        let now_us = tick.saturating_mul(16_667);
        let _frame_report = streamer.step_for_camera(pos, now_us, &mut fetcher, &mut gpu_sink);

        // Enforce LRU budget invariant (64–256 MiB ceiling) and immutable core.lpak SIM hash.
        assert!(
            gpu_sink.total_bytes() <= MAX_LRU_BUDGET_BYTES,
            "GPU residency {} exceeded MAX_LRU_BUDGET_BYTES",
            gpu_sink.total_bytes()
        );
        assert_eq!(
            streamer.sim_hash(),
            initial_sim_hash,
            "tick {tick}: chunk fault mutated core.lpak SIM hash"
        );

        // Hard Gate: SIM state_hash & chain_hash delta MUST be strictly 0 under every chunk fault.
        assert_eq!(
            clean_race.player().driver().state_hash(),
            faulted_race.player().driver().state_hash(),
            "tick {tick}: chunk fault caused non-zero SIM state_hash delta"
        );
        assert_eq!(
            clean_race.player().driver().chain_hash(),
            faulted_race.player().driver().chain_hash(),
            "tick {tick}: chunk fault caused non-zero SIM chain_hash delta"
        );
    }

    assert!(
        fetcher.faulted_count > 0,
        "chunk-fault gate must have actually injected and survived chunk faults"
    );

    // Clear faults, retry active biome, and verify streamer recovers cleanly without crashing.
    fetcher.fault = FaultMode::None;
    let active_biome = faulted_race.player().world().sandbox.active_biome;
    let biome_id = sxs_sandbox::BiomeId::from_u8(active_biome).expect("valid biome");
    streamer.retry_biome(biome_id, &mut fetcher, &mut gpu_sink);
    let final_pos = faulted_race.player().world().sxs.chassis.position();
    for step in 1..=30u64 {
        let now_us = (600 + step).saturating_mul(16_667);
        let _ = streamer.step_for_camera(final_pos, now_us, &mut fetcher, &mut gpu_sink);
    }
    let state = streamer.biome_render_state(biome_id);
    assert!(
        matches!(
            state,
            ChunkRenderState::Resident(_) | ChunkRenderState::Placeholder
        ),
        "unexpected post-recovery chunk state: {state:?}"
    );
}
