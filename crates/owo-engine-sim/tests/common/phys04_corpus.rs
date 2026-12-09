// Shared Tier-3 drop-and-tumble deterministic SimDriver corpus for PHYS-04 native vs wasm32 parity.

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ChassisTumbleWorld {
    header: SimHeader,
    chassis: ChassisState,
}

impl ChassisTumbleWorld {
    fn new(initial_chassis: ChassisState) -> Self {
        Self {
            header: SimHeader::new(0x5048_5953_0004_0001, [0x44; 32]),
            chassis: initial_chassis,
        }
    }
}

struct TumbleInput {
    bvh: StaticBvh,
    config: ChassisConfig,
}

impl World for ChassisTumbleWorld {
    type Input = TumbleInput;

    fn header(&self) -> &SimHeader {
        &self.header
    }

    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.header.tick_count += 1;
        let bp = DualBroadphase::static_only(&input.bvh);
        let _ = step_chassis(&mut self.chassis, &input.config, &ChassisWrench::ZERO, &bp);
    }
}

fn build_phys04_tumble_course() -> StaticBvh {
    let mut tris = Vec::new();
    let s = Fixed::from_int(64);
    let y0 = Fixed::ZERO;

    // Main ground plane (y = 0, .ground).
    tris.push(Triangle::new(
        FxVec3::new(-s, y0, -s),
        FxVec3::new(s, y0, s),
        FxVec3::new(s, y0, -s),
        SurfaceTag::Ground,
    ));
    tris.push(Triangle::new(
        FxVec3::new(-s, y0, -s),
        FxVec3::new(-s, y0, s),
        FxVec3::new(s, y0, s),
        SurfaceTag::Ground,
    ));

    // Angled rock ramp at x in [-4, 4], z in [-4, 4], rising from y = 0 at z = -4 to y = 2.5 at z = 4.
    let r0 = FxVec3::new(Fixed::from_int(-4), y0, Fixed::from_int(-4));
    let r1 = FxVec3::new(Fixed::from_int(4), y0, Fixed::from_int(-4));
    let r2 = FxVec3::new(Fixed::from_int(4), Fixed::from_bits(163_840), Fixed::from_int(4));
    let r3 = FxVec3::new(Fixed::from_int(-4), Fixed::from_bits(163_840), Fixed::from_int(4));
    tris.push(Triangle::new(r0, r2, r1, SurfaceTag::Rock));
    tris.push(Triangle::new(r0, r3, r2, SurfaceTag::Rock));

    // Side rock berm at x = 6 so the tumbling chassis bounces off a sloped wall.
    let w0 = FxVec3::new(Fixed::from_int(6), y0, Fixed::from_int(-12));
    let w1 = FxVec3::new(Fixed::from_int(6), y0, Fixed::from_int(12));
    let w2 = FxVec3::new(Fixed::from_int(8), Fixed::from_int(4), Fixed::from_int(12));
    let w3 = FxVec3::new(Fixed::from_int(8), Fixed::from_int(4), Fixed::from_int(-12));
    tris.push(Triangle::new(w0, w1, w2, SurfaceTag::Rock));
    tris.push(Triangle::new(w0, w2, w3, SurfaceTag::Rock));

    StaticBvh::build(&tris).expect("build PHYS-04 tumble course BVH")
}

/// Run a 600-tick drop-and-tumble replay via `SimDriver<ChassisTumbleWorld>`, verifying
/// invariants and returning `(chain_hash_prefix_u64, final_chassis)` (0 on invariant failure).
fn run_phys04_drop_and_tumble() -> (u64, ChassisState) {
    let bvh = build_phys04_tumble_course();
    let config = ChassisConfig::default();

    // Start inverted/tilted 140 degrees above the angled rock ramp with initial tumble spin.
    let q_init = FxQuat::from_rotation_z(Angle::from_bits(0x638E_38E3))
        * FxQuat::from_rotation_x(Angle::from_bits(0x1C71_C71C));
    let mut initial = ChassisState::at(
        WorldVec3::new(WorldCoord::from_int(0), WorldCoord::from_int(6), WorldCoord::from_int(1)),
        q_init,
    );
    initial.set_velocity(FxVec3::new(Fixed::from_bits(16_384), Fixed::ZERO, Fixed::from_bits(-9_830)));
    initial.set_angular_velocity(FxVec3::new(
        Fixed::from_bits(6_554),
        Fixed::from_bits(-4_915),
        Fixed::from_bits(8_192),
    ));

    let world = ChassisTumbleWorld::new(initial);
    let mut driver = SimDriver::new(world, TumbleInput { bvh, config }).expect("init SimDriver");

    let mut last_receipt = None;
    for _ in 0..600 {
        let receipt = driver.tick();
        let chassis = driver.world().chassis;
        // Verify no floor tunneling and unit quaternion every tick.
        if chassis.position().y.to_fixed_saturating() <= Fixed::ZERO {
            return (0, chassis);
        }
        let norm_err = (chassis.orientation().norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
        if norm_err > 64 {
            return (0, chassis);
        }
        last_receipt = Some(receipt);
    }

    let final_chassis = driver.world().chassis;
    // Must reach a settled rest pose by tick 600.
    if !final_chassis.in_contact()
        || final_chassis.velocity().length() > Fixed::from_bits(2_048)
        || final_chassis.angular_velocity().length() > Fixed::from_bits(2_048)
    {
        return (0, final_chassis);
    }

    let receipt = last_receipt.expect("600 ticks executed");
    let chain_prefix = u64::from_le_bytes([
        receipt.chain_hash[0],
        receipt.chain_hash[1],
        receipt.chain_hash[2],
        receipt.chain_hash[3],
        receipt.chain_hash[4],
        receipt.chain_hash[5],
        receipt.chain_hash[6],
        receipt.chain_hash[7],
    ]);
    (chain_prefix, final_chassis)
}
