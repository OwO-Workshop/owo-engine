// Shared washboard trajectory corpus included by native and wasm32 parity probes.

const GAME02_PARITY_SEED: u64 = 0x5358_5330_0002_0037;
const GAME02_PARITY_MAP_HASH: [u8; 32] = [0x37; 32];

fn game02_washboard_input(tick: u64) -> sxs_sandbox::SxsInput {
    let steer = match (tick / 35) % 4 {
        0 => 0,
        1 => 220,
        2 => 0,
        _ => -220,
    };
    let deg = i32::try_from((tick * 2) % 360).unwrap_or(0);
    sxs_sandbox::SxsInput {
        throttle: 900,
        brake: if tick.is_multiple_of(80) { 350 } else { 0 },
        steer,
        handbrake: u8::from(tick.is_multiple_of(95)),
        input_ref_yaw: owo_engine_math::Angle::from_degrees_int(deg),
    }
}

/// Run the canonical 240-tick washboard trajectory and return three 64-bit hash prefixes:
/// `(state_hash_u64, chain_hash_u64, articulation_chain_hash_u64)`.
fn run_game02_washboard_parity() -> (u64, u64, u64) {
    let bvh = std::sync::Arc::new(sxs_sandbox::build_washboard_course(
        owo_engine_sim::SurfaceTag::Rock,
    ));
    let cfg = owo_engine_sim::SxsConfig::default();
    let initial = sxs_sandbox::SxsCourseWorld(sxs_sandbox::SxsWorld::new(
        GAME02_PARITY_SEED,
        GAME02_PARITY_MAP_HASH,
    ));
    let Ok(mut driver) = owo_engine_sim::SimDriver::new(
        initial,
        sxs_sandbox::SxsCourseInput::new(sxs_sandbox::SxsInput::default(), std::sync::Arc::clone(&bvh)),
    ) else {
        return (0, 0, 0);
    };

    let mut art_chain = blake3::Hasher::new();
    art_chain.update(b"sxs-sandbox/washboard-art-chain/v1");

    for tick in 1_u64..=240 {
        let ctrl = game02_washboard_input(tick);
        if driver
            .set_input_for_tick(
                tick,
                sxs_sandbox::SxsCourseInput::new(ctrl, std::sync::Arc::clone(&bvh)),
            )
            .is_err()
        {
            return (0, 0, 0);
        }
        if driver.try_tick().is_err() {
            return (0, 0, 0);
        }
        let art = sxs_sandbox::SxsArticulation::derive(&driver.world().0, &cfg);
        art_chain.update(&art.blake3_hash());
    }

    let state = driver.state_hash();
    let chain = driver.chain_hash();
    let art = *art_chain.finalize().as_bytes();

    let first_u64 = |h: [u8; 32]| {
        u64::from_le_bytes([h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]])
    };
    (first_u64(state), first_u64(chain), first_u64(art))
}
