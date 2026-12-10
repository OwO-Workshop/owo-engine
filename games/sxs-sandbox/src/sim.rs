//! Deterministic `#[repr(C)] SxsWorld` (`SxsChassis` + `WheelState[4]`) backed by
//! `PHYS-05` (`owo_engine_sim::step_sxs_with_origin`).

use std::sync::{Arc, OnceLock};

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{Angle, Fixed, FxQuat, FxVec3, WorldCoord, WorldVec3};
use owo_engine_sim::{
    ChassisState, DrivetrainMode, DualBroadphase, SimHeader, StaticBvh, SurfaceTag, SxsConfig,
    SxsInput as PhysSxsInput, SxsState, SxsStepReport, SxsVisualReadout, Triangle, WHEEL_COUNT,
    WheelState, World, step_sxs_with_origin,
};

/// Canonical `PHYS-04`/`PHYS-05` rigid-body chassis state embedded inside [`SxsWorld`].
pub type SxsChassis = ChassisState;

/// Default initial chassis spawn height (`0.90` units above `y = 0`) so wheels settle cleanly
/// onto ground without initial hull penetration.
pub const DEFAULT_SPAWN_Y: WorldCoord = WorldCoord::from_bits(58_982); // 0.90

/// Canonical byte width of one serialized [`SxsInput`] frame in a `.tape` replay.
pub const SXS_TAPE_FRAME_BYTES: usize = 12;

/// Canonical deterministic driving input applied on each simulation tick.
///
/// `throttle`, `brake`, and `steer` are milli-units in `[-1000, 1000]` (clamped on conversion
/// to `PHYS-05` `I16F16` `[-1.0, 1.0]` / `[0.0, 1.0]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SxsInput {
    pub throttle: i16,
    pub brake: i16,
    pub steer: i16,
    pub handbrake: u8,
    pub input_ref_yaw: Angle,
}

impl SxsInput {
    /// Convert milli-unit driving controls into a clamped `PHYS-05` [`owo_engine_sim::SxsInput`].
    #[inline]
    pub const fn to_phys_input(self, drivetrain: DrivetrainMode) -> PhysSxsInput {
        PhysSxsInput::new(
            milli_to_fixed(self.throttle, -1_000),
            milli_to_fixed(self.brake, 0),
            milli_to_fixed(self.steer, -1_000),
            drivetrain,
            self.handbrake != 0,
        )
    }

    /// Encode this input into its canonical 12-byte little-endian `.tape` frame layout.
    #[inline]
    pub const fn to_le_bytes(self) -> [u8; SXS_TAPE_FRAME_BYTES] {
        let t = clamp_i16(self.throttle, -1_000, 1_000).to_le_bytes();
        let b = clamp_i16(self.brake, 0, 1_000).to_le_bytes();
        let s = clamp_i16(self.steer, -1_000, 1_000).to_le_bytes();
        let hb = if self.handbrake != 0 { 1u8 } else { 0u8 };
        let yaw = self.input_ref_yaw.to_bits().to_le_bytes();
        [
            t[0], t[1], b[0], b[1], s[0], s[1], hb, 0, yaw[0], yaw[1], yaw[2], yaw[3],
        ]
    }

    /// Decode a canonical 12-byte little-endian `.tape` frame, clamping all fields fail-closed.
    #[inline]
    pub const fn from_le_bytes(bytes: [u8; SXS_TAPE_FRAME_BYTES]) -> Self {
        let throttle = clamp_i16(i16::from_le_bytes([bytes[0], bytes[1]]), -1_000, 1_000);
        let brake = clamp_i16(i16::from_le_bytes([bytes[2], bytes[3]]), 0, 1_000);
        let steer = clamp_i16(i16::from_le_bytes([bytes[4], bytes[5]]), -1_000, 1_000);
        let handbrake = if bytes[6] != 0 { 1 } else { 0 };
        let yaw = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        Self {
            throttle,
            brake,
            steer,
            handbrake,
            input_ref_yaw: Angle::from_bits(yaw),
        }
    }
}

#[inline]
const fn clamp_i16(v: i16, min: i16, max: i16) -> i16 {
    if v < min {
        min
    } else if v > max {
        max
    } else {
        v
    }
}

/// Convert milli-units clamped to `[min, 1000]` into `I16F16` via exact integer ratio.
#[inline]
const fn milli_to_fixed(milli: i16, min: i16) -> Fixed {
    let clamped = if milli < min {
        min
    } else if milli > 1_000 {
        1_000
    } else {
        milli
    };
    Fixed::saturating_from_ratio(clamped as i32, 1_000)
}

/// 296-byte zero-padding `#[repr(C)]` POD SxS simulation world with [`SimHeader`] at byte offset `0`.
///
/// Embeds [`SxsChassis`] and `[WheelState; 4]` directly so `Snapshot = memcpy` and `blake3`
/// hashing capture the entire 4-wheel vehicle state atomically.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SxsWorld {
    /// Mandatory simulation header at byte offset `0` (96 bytes).
    pub header: SimHeader,
    /// Single-rigid-body chassis state (72 bytes).
    pub chassis: SxsChassis,
    /// Per-wheel swept-sphere suspension and spin state `[FL, FR, RL, RR]` (112 bytes).
    pub wheels: [WheelState; WHEEL_COUNT],
    /// Current front steering yaw angle in signed BAM (`i32`, 4 bytes).
    pub steer_angle_bits: i32,
    /// Mechanical camera reference yaw in BAM (`u32`, 4 bytes).
    pub input_ref_yaw_bam: u32,
    /// Active [`DrivetrainMode`] discriminant (`0 = TwoWd`, `1 = FourWd`, `2 = DiffLock`).
    pub drivetrain_mode: u8,
    pub _pad: [u8; 7],
}

const _: () = assert!(core::mem::size_of::<SxsWorld>() == 296);
const _: () = assert!(core::mem::offset_of!(SxsWorld, header) == 0);

impl SxsWorld {
    /// Construct a fresh `SxsWorld` at `(0, DEFAULT_SPAWN_Y, 0)` with identity orientation.
    #[inline]
    pub fn new(world_seed: u64, map_hash: [u8; 32]) -> Self {
        Self::at(
            world_seed,
            map_hash,
            WorldVec3::new(WorldCoord::ZERO, DEFAULT_SPAWN_Y, WorldCoord::ZERO),
            FxQuat::IDENTITY,
        )
    }

    /// Construct a fresh `SxsWorld` at an explicit `position` (`I48F16`) and `orientation` (`I2F30`).
    #[inline]
    pub fn at(
        world_seed: u64,
        map_hash: [u8; 32],
        position: WorldVec3,
        orientation: FxQuat,
    ) -> Self {
        let initial = SxsState::at(position, orientation);
        Self {
            header: SimHeader::new(world_seed, map_hash),
            chassis: initial.chassis,
            wheels: initial.wheels,
            steer_angle_bits: initial.steer_angle_bits,
            input_ref_yaw_bam: 0,
            drivetrain_mode: initial.drivetrain_mode,
            _pad: [0; 7],
        }
    }

    /// Return the active [`DrivetrainMode`] (falls back to `FourWd` on out-of-range discriminants).
    #[inline]
    pub const fn drivetrain_mode(&self) -> DrivetrainMode {
        match DrivetrainMode::from_u8(self.drivetrain_mode) {
            Some(mode) => mode,
            None => DrivetrainMode::FourWd,
        }
    }

    /// Select the active [`DrivetrainMode`] (`TwoWd`, `FourWd`, or `DiffLock`).
    #[inline]
    pub fn set_drivetrain_mode(&mut self, mode: DrivetrainMode) {
        self.drivetrain_mode = mode.to_u8();
    }

    /// Project the embedded chassis + 4 wheels into a [`SxsState`] value for `PHYS-05` interop.
    #[inline]
    pub const fn sxs_state(&self) -> SxsState {
        SxsState {
            chassis: self.chassis,
            wheels: self.wheels,
            steer_angle_bits: self.steer_angle_bits,
            drivetrain_mode: self.drivetrain_mode,
            _pad: [0; 3],
        }
    }

    /// Derive read-only `PHYS-05` [`SxsVisualReadout`] without mutating simulation state.
    #[inline]
    pub const fn visual_readout(&self) -> SxsVisualReadout {
        self.sxs_state().visual_readout()
    }

    /// Step `SxsWorld` by one deterministic tick using `PHYS-05` against `broadphase`.
    pub fn step_on_broadphase(
        &mut self,
        input: &SxsInput,
        config: &SxsConfig,
        broadphase: &DualBroadphase<'_>,
        bvh_origin: WorldVec3,
    ) -> SxsStepReport {
        self.header.tick_count = self.header.tick_count.wrapping_add(1);
        self.input_ref_yaw_bam = input.input_ref_yaw.to_bits();
        self._pad = [0; 7];

        let mode = self.drivetrain_mode();
        let phys_input = input.to_phys_input(mode);
        let mut sxs = self.sxs_state();
        let report = step_sxs_with_origin(&mut sxs, config, &phys_input, broadphase, bvh_origin);

        self.chassis = sxs.chassis;
        self.wheels = sxs.wheels;
        self.steer_angle_bits = sxs.steer_angle_bits;
        self.drivetrain_mode = sxs.drivetrain_mode;
        report
    }
}

/// Cached flat-ground `StaticBvh` (`y = 0`, `±256` units) used by standalone `World::step`.
fn default_flat_ground_bvh() -> &'static StaticBvh {
    static FLAT_GROUND: OnceLock<StaticBvh> = OnceLock::new();
    FLAT_GROUND.get_or_init(|| build_flat_ground_bvh(SurfaceTag::Ground))
}

/// Build a deterministic flat ground plane (`y = 0`, `±256` units) with `surface`.
pub fn build_flat_ground_bvh(surface: SurfaceTag) -> StaticBvh {
    let s = Fixed::from_int(256);
    let tris = [
        Triangle::new(
            FxVec3::new(s.saturating_neg(), Fixed::ZERO, s.saturating_neg()),
            FxVec3::new(s, Fixed::ZERO, s),
            FxVec3::new(s, Fixed::ZERO, s.saturating_neg()),
            surface,
        ),
        Triangle::new(
            FxVec3::new(s.saturating_neg(), Fixed::ZERO, s.saturating_neg()),
            FxVec3::new(s.saturating_neg(), Fixed::ZERO, s),
            FxVec3::new(s, Fixed::ZERO, s),
            surface,
        ),
    ];
    StaticBvh::build(&tris).expect("flat ground BVH must build")
}

/// Build a deterministic test washboard course along `+Z`:
/// - Flat launch apron from `z = -24` to `z = 6`,
/// - `24` symmetric triangular washboard ribs (`pitch = 2.0`, `height = 0.22`) from `z = 6` to `z = 54`,
/// - Flat runout from `z = 54` to `z = 120`.
///
/// Driving across the ribs exercises all 4 wheels' suspension travel, anti-roll, and bump stops.
pub fn build_washboard_course(surface: SurfaceTag) -> StaticBvh {
    let half_w = Fixed::from_int(24);
    let mut tris = Vec::with_capacity(110);

    // Helper closure to push a quad (two +Y-facing triangles) between (z0, y0) and (z1, y1).
    let mut push_strip = |z0: Fixed, y0: Fixed, z1: Fixed, y1: Fixed| {
        let bl = FxVec3::new(half_w.saturating_neg(), y0, z0);
        let br = FxVec3::new(half_w, y0, z0);
        let tl = FxVec3::new(half_w.saturating_neg(), y1, z1);
        let tr = FxVec3::new(half_w, y1, z1);
        // Winding chosen so cross(b - a, c - a) points +Y.
        tris.push(Triangle::new(bl, tl, tr, surface));
        tris.push(Triangle::new(bl, tr, br, surface));
    };

    // Flat launch apron
    push_strip(
        Fixed::from_int(-24),
        Fixed::ZERO,
        Fixed::from_int(6),
        Fixed::ZERO,
    );

    // 24 washboard ribs: each rib rises over 1.0 unit and falls over 1.0 unit.
    let ridge_h = Fixed::from_bits(14_418); // ~0.22 units
    let mut z = Fixed::from_int(6);
    for _ in 0..24_u32 {
        let z_peak = z.saturating_add(Fixed::ONE);
        let z_end = z_peak.saturating_add(Fixed::ONE);
        push_strip(z, Fixed::ZERO, z_peak, ridge_h);
        push_strip(z_peak, ridge_h, z_end, Fixed::ZERO);
        z = z_end;
    }

    // Flat runout
    push_strip(z, Fixed::ZERO, Fixed::from_int(120), Fixed::ZERO);

    StaticBvh::build(&tris).expect("washboard BVH must build")
}

impl World for SxsWorld {
    type Input = SxsInput;

    #[inline]
    fn header(&self) -> &SimHeader {
        &self.header
    }

    #[inline]
    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        let config = SxsConfig::default();
        let broadphase = DualBroadphase::static_only(default_flat_ground_bvh());
        let _ = self.step_on_broadphase(input, &config, &broadphase, WorldVec3::ZERO);
    }
}

/// Transparent 296-byte `#[repr(C)]` wrapper enabling [`owo_engine_sim::SimDriver`] to step
/// [`SxsWorld`] against an explicit terrain [`StaticBvh`] and [`SxsConfig`].
///
/// Shares the exact byte representation and `SimHeader` offset (`0`) of [`SxsWorld`], so its
/// `state_hash` and `chain_hash` are bit-identical to [`SxsWorld`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SxsCourseWorld(pub SxsWorld);

const _: () = assert!(core::mem::size_of::<SxsCourseWorld>() == core::mem::size_of::<SxsWorld>());

/// Input bundle for stepping [`SxsCourseWorld`] inside [`owo_engine_sim::SimDriver`].
#[derive(Clone, Debug)]
pub struct SxsCourseInput {
    pub input: SxsInput,
    pub config: SxsConfig,
    pub bvh: Arc<StaticBvh>,
    pub bvh_origin: WorldVec3,
}

impl SxsCourseInput {
    /// Construct a course input with `SxsConfig::default()` and `WorldVec3::ZERO` origin.
    pub fn new(input: SxsInput, bvh: Arc<StaticBvh>) -> Self {
        Self {
            input,
            config: SxsConfig::default(),
            bvh,
            bvh_origin: WorldVec3::ZERO,
        }
    }
}

impl World for SxsCourseWorld {
    type Input = SxsCourseInput;

    #[inline]
    fn header(&self) -> &SimHeader {
        &self.0.header
    }

    #[inline]
    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.0.header
    }

    fn step(&mut self, input: &Self::Input) {
        let broadphase = DualBroadphase::static_only(&input.bvh);
        let _ =
            self.0
                .step_on_broadphase(&input.input, &input.config, &broadphase, input.bvh_origin);
    }
}
