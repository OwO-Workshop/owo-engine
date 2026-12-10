// Shared Tier 3 (Sim) deterministic replay corpus for GAME-04 native vs wasm32 parity.

use std::sync::Arc;

use owo_engine_math::{Fixed, FxQuat, FxVec3, WorldCoord, WorldVec3};
use owo_engine_sim::{StaticBvh, SurfaceTag, Triangle};
use sxs_sandbox::{
    BiomeId, DEFAULT_SPAWN_Y, SandboxCheckpoint, SandboxMode, SxsInput, SxsPreset,
    SxsSandboxSession, build_washboard_course,
};

fn build_ramp_and_track_bvh() -> Arc<StaticBvh> {
    let half_w = Fixed::from_int(24);
    let mut tris = Vec::with_capacity(16);

    let mut push_strip = |z0: Fixed, y0: Fixed, z1: Fixed, y1: Fixed, surface: SurfaceTag| {
        let bl = FxVec3::new(half_w.saturating_neg(), y0, z0);
        let br = FxVec3::new(half_w, y0, z0);
        let tl = FxVec3::new(half_w.saturating_neg(), y1, z1);
        let tr = FxVec3::new(half_w, y1, z1);
        tris.push(Triangle::new(bl, tl, tr, surface));
        tris.push(Triangle::new(bl, tr, br, surface));
    };

    // Launch runway -> jump ramp -> drop -> flat landing apron.
    push_strip(
        Fixed::from_int(-20),
        Fixed::ZERO,
        Fixed::from_int(14),
        Fixed::ZERO,
        SurfaceTag::Sand,
    );
    push_strip(
        Fixed::from_int(14),
        Fixed::ZERO,
        Fixed::from_int(22),
        Fixed::from_bits(163_840), // 2.5 m ramp crest
        SurfaceTag::Sand,
    );
    push_strip(
        Fixed::from_int(22),
        Fixed::ZERO,
        Fixed::from_int(160),
        Fixed::ZERO,
        SurfaceTag::Sand,
    );

    Arc::new(StaticBvh::build(&tris).expect("ramp track BVH must build"))
}

fn first_u64_le(bytes: [u8; 32]) -> u64 {
    let mut buf = [0_u8; 8];
    buf.copy_from_slice(&bytes[0..8]);
    u64::from_le_bytes(buf)
}

/// Runs a multi-mode, multi-preset deterministic SxS sandbox scenario and returns
/// `(state_hash_lo, chain_hash_lo, hud_digest_lo, score_u64)`.
pub fn run_game04_sandbox_parity() -> (u64, u64, u64, u64) {
    let seed = 0x4741_4D45_0004_0040_u64;
    let map_hash = *blake3::hash(b"game-04-parity-map-v1").as_bytes();

    let washboard = Arc::new(build_washboard_course(SurfaceTag::Rock));
    let ramp_track = build_ramp_and_track_bvh();

    let checkpoints = vec![
        SandboxCheckpoint {
            id: 0,
            x_m: 0,
            z_m: 8,
            radius_m: 6,
            biome: BiomeId::RedRockCanyon,
        },
        SandboxCheckpoint {
            id: 1,
            x_m: 0,
            z_m: 18,
            radius_m: 6,
            biome: BiomeId::DesertDunes,
        },
        SandboxCheckpoint {
            id: 2,
            x_m: 0,
            z_m: 32,
            radius_m: 8,
            biome: BiomeId::DesertDunes,
        },
    ];

    let mut session = SxsSandboxSession::with_spawn_and_checkpoints(
        seed,
        map_hash,
        WorldVec3::new(WorldCoord::ZERO, DEFAULT_SPAWN_Y, WorldCoord::ZERO),
        FxQuat::IDENTITY,
        SxsPreset::RockCrawler,
        checkpoints,
        Arc::clone(&washboard),
    )
    .expect("session init");

    // Phase 1: RockCrawl mode with rock_crawler.rhai over washboard (90 ticks).
    session.set_mode(SandboxMode::RockCrawl);
    let crawl_input = SxsInput {
        throttle: 550,
        brake: 0,
        steer: 0,
        handbrake: 0,
        input_ref_yaw: owo_engine_math::Angle::ZERO,
    };
    for _ in 0..90 {
        session
            .step_tick(crawl_input, Arc::clone(&washboard))
            .expect("crawl tick");
    }

    // Phase 2: Switch to dune_runner.rhai + Checkpoint mode on ramp track (90 ticks).
    session
        .switch_preset(SxsPreset::DuneRunner)
        .expect("switch to dune_runner");
    session.set_mode(SandboxMode::Checkpoint);
    let fast_input = SxsInput {
        throttle: 1_000,
        brake: 0,
        steer: 0,
        handbrake: 0,
        input_ref_yaw: owo_engine_math::Angle::ZERO,
    };
    for _ in 0..90 {
        session
            .step_tick(fast_input, Arc::clone(&ramp_track))
            .expect("checkpoint tick");
    }

    // Phase 3: Jump mode (60 ticks).
    session.set_mode(SandboxMode::Jump);
    for _ in 0..60 {
        session
            .step_tick(fast_input, Arc::clone(&ramp_track))
            .expect("jump tick");
    }

    let state_h = first_u64_le(session.driver().state_hash());
    let chain_h = first_u64_le(session.driver().chain_hash());
    let hud_h = first_u64_le(session.hud().digest());
    let score = u64::try_from(session.hud().score().max(0)).unwrap_or(0);
    (state_h, chain_h, hud_h, score)
}
