// Shared Tier-3 deterministic SimDriver corpus for PHYS-05 native vs wasm32 parity:
// 1. Rock-crawl (DiffLock over staggered .rock ledges)
// 2. Jump-landing (4WD launch off ramp -> airborne -> hard bump-stop landing)
// 3. Ice-drift (2WD high-slip drift across .ice sheet)

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SxsScenarioWorld {
    header: SimHeader,
    sxs: SxsState,
}

impl SxsScenarioWorld {
    fn new(seed: u64, map_tag: u8, initial_sxs: SxsState) -> Self {
        Self {
            header: SimHeader::new(seed, [map_tag; 32]),
            sxs: initial_sxs,
        }
    }
}

struct SxsScenarioInput {
    bvh: StaticBvh,
    config: SxsConfig,
    control: SxsInput,
}

impl World for SxsScenarioWorld {
    type Input = SxsScenarioInput;

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.header.tick_count += 1;
        let bp = DualBroadphase::static_only(&input.bvh);
        let _ = step_sxs(&mut self.sxs, &input.config, &input.control, &bp);
    }
}

fn push_quad(tris: &mut Vec<Triangle>, a: FxVec3, b: FxVec3, c: FxVec3, d: FxVec3, s: SurfaceTag) {
    tris.push(Triangle::new(a, c, b, s));
    tris.push(Triangle::new(a, d, c, s));
}

fn build_rock_crawl_course() -> StaticBvh {
    let mut tris = Vec::new();
    let s = Fixed::from_int(64);
    // Flat .rock approach apron
    push_quad(
        &mut tris,
        FxVec3::new(-s, Fixed::ZERO, -s),
        FxVec3::new(s, Fixed::ZERO, -s),
        FxVec3::new(s, Fixed::ZERO, s),
        FxVec3::new(-s, Fixed::ZERO, s),
        SurfaceTag::Rock,
    );

    // Gentle stepped rock ramp rising to y = 2.0 from z = 3 to z = 20
    let w = Fixed::from_int(8);
    push_quad(
        &mut tris,
        FxVec3::new(-w, Fixed::ZERO, Fixed::from_int(3)),
        FxVec3::new(w, Fixed::ZERO, Fixed::from_int(3)),
        FxVec3::new(w, Fixed::from_int(2), Fixed::from_int(20)),
        FxVec3::new(-w, Fixed::from_int(2), Fixed::from_int(20)),
        SurfaceTag::Rock,
    );
    // Top rock plateau
    push_quad(
        &mut tris,
        FxVec3::new(-w, Fixed::from_int(2), Fixed::from_int(20)),
        FxVec3::new(w, Fixed::from_int(2), Fixed::from_int(20)),
        FxVec3::new(w, Fixed::from_int(2), Fixed::from_int(36)),
        FxVec3::new(-w, Fixed::from_int(2), Fixed::from_int(36)),
        SurfaceTag::Rock,
    );

    // Staggered left boulder ridge on the ramp for articulation + DiffLock load transfer
    push_quad(
        &mut tris,
        FxVec3::new(Fixed::from_int(-4), Fixed::from_bits(26_214), Fixed::from_int(7)),
        FxVec3::new(Fixed::ZERO, Fixed::from_bits(26_214), Fixed::from_int(7)),
        FxVec3::new(Fixed::ZERO, Fixed::from_bits(65_536), Fixed::from_int(11)),
        FxVec3::new(Fixed::from_int(-4), Fixed::from_bits(65_536), Fixed::from_int(11)),
        SurfaceTag::Rock,
    );

    StaticBvh::build(&tris).expect("build rock-crawl BVH")
}

fn build_jump_landing_course() -> StaticBvh {
    let mut tris = Vec::new();
    let s = Fixed::from_int(96);
    // Landing plain (.ground)
    push_quad(
        &mut tris,
        FxVec3::new(-s, Fixed::ZERO, -s),
        FxVec3::new(s, Fixed::ZERO, -s),
        FxVec3::new(s, Fixed::ZERO, s),
        FxVec3::new(-s, Fixed::ZERO, s),
        SurfaceTag::Ground,
    );

    // Takeoff wood ramp from z = 4..14 rising to y = 2.5
    let w = Fixed::from_int(6);
    let h = Fixed::from_bits(163_840); // 2.5
    push_quad(
        &mut tris,
        FxVec3::new(-w, Fixed::ZERO, Fixed::from_int(4)),
        FxVec3::new(w, Fixed::ZERO, Fixed::from_int(4)),
        FxVec3::new(w, h, Fixed::from_int(14)),
        FxVec3::new(-w, h, Fixed::from_int(14)),
        SurfaceTag::Wood,
    );

    StaticBvh::build(&tris).expect("build jump-landing BVH")
}

fn build_ice_drift_course() -> StaticBvh {
    let mut tris = Vec::new();
    let s = Fixed::from_int(128);
    push_quad(
        &mut tris,
        FxVec3::new(-s, Fixed::ZERO, -s),
        FxVec3::new(s, Fixed::ZERO, -s),
        FxVec3::new(s, Fixed::ZERO, s),
        FxVec3::new(-s, Fixed::ZERO, s),
        SurfaceTag::Ice,
    );
    StaticBvh::build(&tris).expect("build ice-drift BVH")
}

fn chain_prefix_u64(hash: [u8; 32]) -> u64 {
    u64::from_le_bytes([
        hash[0], hash[1], hash[2], hash[3], hash[4], hash[5], hash[6], hash[7],
    ])
}

fn check_sxs_tick_invariants(sxs: &SxsState, cfg: &SxsConfig) -> bool {
    if sxs.chassis.position().y.to_fixed_saturating() <= Fixed::from_int(-1) {
        return false;
    }
    let norm_err =
        (sxs.chassis.orientation().norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
    if norm_err > 128 {
        return false;
    }
    for w in sxs.wheels {
        if w.normal_load < 0 || w.normal_load > cfg.max_suspension_force.to_bits() {
            return false;
        }
        if w.hub_travel < 0 || w.hub_travel > cfg.rest_length.to_bits() {
            return false;
        }
    }
    true
}

/// Trajectory 1: Rock-crawl in DiffLock climbing staggered `.rock` ledges.
fn run_phys05_rock_crawl() -> u64 {
    let cfg = SxsConfig::default();
    let bvh = build_rock_crawl_course();
    let initial = SxsState::at(
        WorldVec3::new(WorldCoord::ZERO, WorldCoord::from_bits(78_643), WorldCoord::ZERO),
        FxQuat::IDENTITY,
    );
    let world = SxsScenarioWorld::new(0x5048_5953_0005_0001, 0x51, initial);
    let input = SxsScenarioInput {
        bvh,
        config: cfg,
        control: SxsInput::new(
            Fixed::from_bits(45_875), // ~0.70 crawl throttle
            Fixed::ZERO,
            Fixed::ZERO,
            DrivetrainMode::DiffLock,
            false,
        ),
    };
    let mut driver = SimDriver::new(world, input).expect("init rock-crawl driver");
    let mut last_receipt = None;
    let mut max_y = Fixed::ZERO;
    for _ in 0..240 {
        let receipt = driver.tick();
        let sxs = driver.world().sxs;
        if !check_sxs_tick_invariants(&sxs, &cfg) {
            return 0;
        }
        let y = sxs.chassis.position().y.to_fixed_saturating();
        if y > max_y {
            max_y = y;
        }
        last_receipt = Some(receipt);
    }
    let final_sxs = driver.world().sxs;
    // Must climb up the rock ramp (+Z and +Y gain).
    if final_sxs.chassis.position().z.to_fixed_saturating() < Fixed::from_int(8)
        || max_y < Fixed::from_bits(114_688)
    {
        return 0;
    }
    chain_prefix_u64(last_receipt.expect("240 ticks").chain_hash)
}

/// Trajectory 2: Jump-landing in 4WD off a wood ramp onto `.ground`.
fn run_phys05_jump_landing() -> u64 {
    let cfg = SxsConfig::default();
    let bvh = build_jump_landing_course();
    let mut initial = SxsState::at(
        WorldVec3::new(WorldCoord::ZERO, WorldCoord::from_bits(78_643), WorldCoord::ZERO),
        FxQuat::IDENTITY,
    );
    // Give solid approach speed toward the ramp at z = 4..14.
    initial
        .chassis
        .set_velocity(FxVec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_bits(26_214)));

    let world = SxsScenarioWorld::new(0x5048_5953_0005_0002, 0x52, initial);
    let input = SxsScenarioInput {
        bvh,
        config: cfg,
        control: SxsInput::new(
            Fixed::ONE,
            Fixed::ZERO,
            Fixed::ZERO,
            DrivetrainMode::FourWd,
            false,
        ),
    };
    let mut driver = SimDriver::new(world, input).expect("init jump-landing driver");
    let mut last_receipt = None;
    let mut airborne_ticks = 0u32;
    let mut landed_after_air = false;
    for _ in 0..240 {
        let receipt = driver.tick();
        let sxs = driver.world().sxs;
        if !check_sxs_tick_invariants(&sxs, &cfg) {
            return 0;
        }
        let grounded = sxs.wheels.iter().filter(|w| w.grounded != 0).count();
        if grounded == 0 {
            airborne_ticks += 1;
        } else if airborne_ticks >= 5 {
            landed_after_air = true;
        }
        last_receipt = Some(receipt);
    }
    if airborne_ticks < 5 || !landed_after_air {
        return 0;
    }
    chain_prefix_u64(last_receipt.expect("240 ticks").chain_hash)
}

/// Trajectory 3: Ice-drift in 2WD with steering + throttle across `.ice`.
fn run_phys05_ice_drift() -> u64 {
    let cfg = SxsConfig::default();
    let bvh = build_ice_drift_course();
    let mut initial = SxsState::at(
        WorldVec3::new(WorldCoord::ZERO, WorldCoord::from_bits(78_643), WorldCoord::ZERO),
        FxQuat::IDENTITY,
    );
    initial
        .chassis
        .set_velocity(FxVec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_bits(22_938)));

    let world = SxsScenarioWorld::new(0x5048_5953_0005_0003, 0x53, initial);
    let input = SxsScenarioInput {
        bvh,
        config: cfg,
        control: SxsInput::new(
            Fixed::ONE,
            Fixed::ZERO,
            Fixed::from_bits(49_152), // 0.75 steering lock
            DrivetrainMode::TwoWd,
            false,
        ),
    };
    let mut driver = SimDriver::new(world, input).expect("init ice-drift driver");
    let mut last_receipt = None;
    let mut saw_ice = false;
    for _ in 0..240 {
        let receipt = driver.tick();
        let sxs = driver.world().sxs;
        if !check_sxs_tick_invariants(&sxs, &cfg) {
            return 0;
        }
        if sxs
            .wheels
            .iter()
            .any(|w| w.grounded != 0 && w.surface == SurfaceTag::Ice.to_u8())
        {
            saw_ice = true;
        }
        last_receipt = Some(receipt);
    }
    let final_sxs = driver.world().sxs;
    // Must touch ice and exhibit measurable lateral + forward drift displacement.
    if !saw_ice
        || final_sxs.chassis.position().z.to_fixed_saturating() < Fixed::from_int(5)
        || final_sxs
            .chassis
            .position()
            .x
            .to_fixed_saturating()
            .saturating_abs()
            < Fixed::HALF
    {
        return 0;
    }
    chain_prefix_u64(last_receipt.expect("240 ticks").chain_hash)
}

/// Run all three PHYS-05 golden trajectories and return `(rock, jump, ice)` chain hash prefixes.
fn run_phys05_trajectories() -> (u64, u64, u64) {
    (
        run_phys05_rock_crawl(),
        run_phys05_jump_landing(),
        run_phys05_ice_drift(),
    )
}
