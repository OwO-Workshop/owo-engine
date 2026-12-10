// Shared Tier 3 (Sim) deterministic 4-biome autonomous `driver_bot.rhai` loop & `#tape=` ghost
// parity corpus for GAME-05 (compiled identically for native and `wasm32-unknown-unknown`).

use std::sync::Arc;

use owo_engine_math::{FxQuat, WorldCoord, WorldVec3};
use sxs_sandbox::{
    BIOME_COUNT, DEFAULT_SPAWN_Y, DRIVER_BOT_RHAI, GhostStreamState, SANDBOX_WORLD_SEED,
    SandboxMode, SxsGhostRaceSession, build_four_biome_bvh, four_biome_loop_checkpoints,
};

fn first_u64_le(bytes: [u8; 32]) -> u64 {
    let mut buf = [0_u8; 8];
    buf.copy_from_slice(&bytes[0..8]);
    u64::from_le_bytes(buf)
}

/// Runs `scripts/driver_bot.rhai` around the full 4-biome closed loop, verifies all 4 biomes
/// and `lap_count >= 1`, exports `#tape=`, spawns a synchronized ghost from that `#tape=`,
/// and replays in lockstep.
///
/// Returns `(state_hash_lo, bot_chain_hash_lo, ghost_chain_hash_lo, packed_meta)` where
/// `packed_meta = (lap_count << 16) | (visited_biomes_mask << 8) | ghost_verified_bit`.
pub fn run_game05_four_biome_bot_loop_parity() -> (u64, u64, u64, u64) {
    let bvh = Arc::new(build_four_biome_bvh());
    let map_hash = *blake3::hash(b"game-05-4biome-bot-loop-v1").as_bytes();
    let checkpoints = four_biome_loop_checkpoints();
    let spawn_pos = WorldVec3::new(WorldCoord::from_int(-16), DEFAULT_SPAWN_Y, WorldCoord::ZERO);

    let mut race = SxsGhostRaceSession::with_script_and_spawn(
        SANDBOX_WORLD_SEED,
        map_hash,
        spawn_pos,
        FxQuat::IDENTITY,
        DRIVER_BOT_RHAI,
        checkpoints.clone(),
        SandboxMode::Checkpoint,
        Arc::clone(&bvh),
    )
    .expect("bot race session init");

    let mut visited_biomes_mask: u8 = 0;
    let max_ticks: u64 = 6_000;
    let mut completed_ticks: u64 = 0;

    for tick in 1..=max_ticks {
        let (_report, bot_input) = race.step_bot_tick(Arc::clone(&bvh)).expect("bot tick");
        assert!(
            (-1_000..=1_000).contains(&bot_input.throttle),
            "bot throttle out of bounds"
        );
        assert!(
            (0..=1_000).contains(&bot_input.brake),
            "bot brake out of bounds"
        );
        assert!(
            (-1_000..=1_000).contains(&bot_input.steer),
            "bot steer out of bounds"
        );
        assert!(bot_input.handbrake <= 1, "bot handbrake out of bounds");

        let biome_idx = race.player().world().sandbox.active_biome;
        if usize::from(biome_idx) < BIOME_COUNT {
            visited_biomes_mask |= 1u8 << biome_idx;
        }
        if race.player().world().sandbox.lap_count >= 1 {
            completed_ticks = tick;
            break;
        }
    }

    assert!(
        completed_ticks > 0,
        "driver_bot.rhai did not complete full 4-biome loop within {max_ticks} ticks (cp={}, pos=({}, {}))",
        race.player().world().sandbox.checkpoint_index,
        race.player().world().sxs.chassis.position().x.to_bits() >> 16,
        race.player().world().sxs.chassis.position().z.to_bits() >> 16,
    );
    assert_eq!(
        visited_biomes_mask, 0b1111,
        "driver_bot.rhai must visit all 4 biomes (mask={visited_biomes_mask:#06b})"
    );

    let bot_state_hash = race.player().driver().state_hash();
    let bot_chain_hash = race.player().driver().chain_hash();
    let lap_count = u64::from(race.player().world().sandbox.lap_count);
    let fragment = race
        .export_player_tape_fragment()
        .expect("export bot #tape=");
    assert!(fragment.starts_with("#tape="));

    // Spawn synchronized ghost from the exported #tape= URL and race a second identical bot in lockstep.
    let mut ghost_race = SxsGhostRaceSession::with_script_and_spawn(
        SANDBOX_WORLD_SEED,
        map_hash,
        spawn_pos,
        FxQuat::IDENTITY,
        DRIVER_BOT_RHAI,
        checkpoints,
        SandboxMode::Checkpoint,
        Arc::clone(&bvh),
    )
    .expect("ghost race init");
    let ghost_ticks = ghost_race
        .spawn_ghost_from_fragment(&fragment, Arc::clone(&bvh))
        .expect("spawn ghost from #tape=");
    assert_eq!(ghost_ticks, completed_ticks);

    for _ in 0..completed_ticks {
        let (rep, _) = ghost_race
            .step_bot_tick(Arc::clone(&bvh))
            .expect("lockstep ghost tick");
        assert_eq!(rep.sync.delta_z_mm, 0, "identical bot vs ghost must stay locked at 0 mm delta");
        assert_eq!(rep.sync.delta_checkpoints, 0);
    }

    assert_eq!(ghost_race.ghost_state(), GhostStreamState::Finished);
    let final_sync = ghost_race.sync_delta();
    assert!(
        final_sync.ghost_chain_verified,
        "ghost chain_hash must verify bit-exact against #tape="
    );
    let ghost_chain_hash = ghost_race
        .ghost()
        .expect("ghost present")
        .driver()
        .chain_hash();
    assert_eq!(ghost_chain_hash, bot_chain_hash);

    let packed_meta = (lap_count << 16)
        | (u64::from(visited_biomes_mask) << 8)
        | u64::from(final_sync.ghost_chain_verified);

    (
        first_u64_le(bot_state_hash),
        first_u64_le(bot_chain_hash),
        first_u64_le(ghost_chain_hash),
        packed_meta,
    )
}
