//! Deterministic 4-wheel Side-by-Side (SxS / UTV) swept-sphere suspension,
//! Pacejka-lite biome tire LUT, selectable `2WD / 4WD / DiffLock` drivetrain,
//! and read-only derived visual articulation (`PHYS-05`).
//!
//! Zero floats, zero `i128`, zero `HashMap`/`HashSet`, zero per-tick heap allocations;
//! bit-identical across native and `wasm32-unknown-unknown`.

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{Angle, Fixed, FxQuat, FxVec3, UnitFixed, UnitVec3, WorldVec3, isqrt_u64};

use crate::{
    ChassisConfig, ChassisState, ChassisStepReport, ChassisWrench, DualBroadphase, Sphere,
    SurfaceTag, step_chassis_with_origin,
};

/// Canonical wheel index for Front-Left (`-X`, `+Z`).
pub const WHEEL_FL: usize = 0;
/// Canonical wheel index for Front-Right (`+X`, `+Z`).
pub const WHEEL_FR: usize = 1;
/// Canonical wheel index for Rear-Left (`-X`, `-Z`).
pub const WHEEL_RL: usize = 2;
/// Canonical wheel index for Rear-Right (`+X`, `-Z`).
pub const WHEEL_RR: usize = 3;
/// Total number of wheels on the SxS vehicle.
pub const WHEEL_COUNT: usize = 4;

/// Conversion multiplier from `I16F16` radians to `u32` BAM (`round(2^32 / (2 * pi))`).
const RAD_TO_BAM_SCALE: u64 = 683_565_276;

/// 65-sample Pacejka-lite normalized grip curve in `I2F30` (`B=6.5, C=1.55, E=0.35`, peak=1.0).
///
/// Indexed by normalized slip `u in [0, 1]` with `64` intervals and linear interpolation.
const PACEJKA_LUT: [i32; 65] = [
    0,
    167_581_091,
    326_764_309,
    470_925_689,
    596_204_987,
    701_484_145,
    787_689_361,
    856_913_941,
    911_694_748,
    954_548_284,
    987_733_917,
    1_013_168_693,
    1_032_425_996,
    1_046_772_387,
    1_057_216_658,
    1_064_558_263,
    1_069_429_869,
    1_072_332_597,
    1_073_664_296,
    1_073_741_824,
    1_072_818_437,
    1_071_097_315,
    1_068_742_062,
    1_065_884_883,
    1_062_632_955,
    1_059_073_422,
    1_055_277_319,
    1_051_302_672,
    1_047_196_961,
    1_042_999_079,
    1_038_740_907,
    1_034_448_575,
    1_030_143_487,
    1_025_843_149,
    1_021_561_842,
    1_017_311_178,
    1_013_100_553,
    1_008_937_519,
    1_004_828_090,
    1_000_777_003,
    996_787_925,
    992_863_632,
    989_006_158,
    985_216_914,
    981_496_796,
    977_846_269,
    974_265_440,
    970_754_121,
    967_311_880,
    963_938_085,
    960_631_941,
    957_392_520,
    954_218_788,
    951_109_629,
    948_063_862,
    945_080_256,
    942_157_547,
    939_294_445,
    936_489_647,
    933_741_841,
    931_049_718,
    928_411_973,
    925_827_312,
    923_294_455,
    920_812_138,
];

/// Selectable SxS drivetrain mode.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DrivetrainMode {
    /// Rear-wheel drive (`RL` + `RR` 50/50 split).
    TwoWd = 0,
    /// Open 4-wheel drive (25% torque per wheel).
    #[default]
    FourWd = 1,
    /// Locked 4-wheel drive (transfers torque to grounded wheels and equalizes wheel spin speeds).
    DiffLock = 2,
}

impl DrivetrainMode {
    /// Numeric discriminant (`0..=2`).
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Decode from numeric discriminant (`0..=2`).
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::TwoWd),
            1 => Some(Self::FourWd),
            2 => Some(Self::DiffLock),
            _ => None,
        }
    }
}

/// Deterministic biome tire grip parameters keyed by [`SurfaceTag`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TireSurfaceProfile {
    /// Peak friction coefficient (`I2F30` in `[0, 1]`).
    pub peak_grip: UnitFixed,
    /// Slip stiffness multiplier (`I16F16`) scaling how quickly grip builds with slip.
    pub slip_stiffness: Fixed,
    /// Rolling resistance coefficient (`I2F30`) applied against longitudinal ground velocity.
    pub rolling_resistance: UnitFixed,
}

/// Lookup deterministic [`TireSurfaceProfile`] for a biome [`SurfaceTag`].
#[inline]
pub const fn tire_surface_profile(surface: SurfaceTag) -> TireSurfaceProfile {
    match surface {
        SurfaceTag::Rock => TireSurfaceProfile {
            peak_grip: UnitFixed::ONE,
            slip_stiffness: Fixed::from_bits(75_366), // 1.15
            rolling_resistance: UnitFixed::saturating_from_ratio(15, 1_000),
        },
        SurfaceTag::Ground => TireSurfaceProfile {
            peak_grip: UnitFixed::saturating_from_ratio(92, 100),
            slip_stiffness: Fixed::ONE,
            rolling_resistance: UnitFixed::saturating_from_ratio(20, 1_000),
        },
        SurfaceTag::Wood => TireSurfaceProfile {
            peak_grip: UnitFixed::saturating_from_ratio(85, 100),
            slip_stiffness: Fixed::from_bits(62_259), // 0.95
            rolling_resistance: UnitFixed::saturating_from_ratio(15, 1_000),
        },
        SurfaceTag::Sand => TireSurfaceProfile {
            peak_grip: UnitFixed::saturating_from_ratio(65, 100),
            slip_stiffness: Fixed::from_bits(49_152), // 0.75
            rolling_resistance: UnitFixed::saturating_from_ratio(50, 1_000),
        },
        SurfaceTag::Snow => TireSurfaceProfile {
            peak_grip: UnitFixed::saturating_from_ratio(45, 100),
            slip_stiffness: Fixed::from_bits(39_322), // 0.60
            rolling_resistance: UnitFixed::saturating_from_ratio(40, 1_000),
        },
        SurfaceTag::Mud => TireSurfaceProfile {
            peak_grip: UnitFixed::saturating_from_ratio(30, 100),
            slip_stiffness: Fixed::HALF,
            rolling_resistance: UnitFixed::saturating_from_ratio(80, 1_000),
        },
        SurfaceTag::Ice => TireSurfaceProfile {
            peak_grip: UnitFixed::saturating_from_ratio(10, 100),
            slip_stiffness: Fixed::from_bits(26_214), // 0.40
            rolling_resistance: UnitFixed::saturating_from_ratio(5, 1_000),
        },
    }
}

/// Evaluate the normalized Pacejka-lite LUT curve (`I2F30` in `[0, 1]`) for any `I16F16` slip.
///
/// Symmetric in sign (`f(-s) == f(s)`), `0` at `s = 0`, peaks at `1.0`, and saturates smoothly
/// at the high-slip plateau for `|s| >= 1.0`.
pub const fn pacejka_lite_curve(slip: Fixed) -> UnitFixed {
    let abs_bits = slip.to_bits().unsigned_abs();
    if abs_bits == 0 {
        return UnitFixed::ZERO;
    }
    let scale = Fixed::SCALE as u32;
    if abs_bits >= scale {
        return UnitFixed::from_bits(PACEJKA_LUT[64]);
    }
    // Map [0, 65536) onto 64 intervals of width 1024 (1 << 10).
    let idx = (abs_bits >> 10) as usize;
    let frac = (abs_bits & 1_023) as i64;
    let y0 = PACEJKA_LUT[idx] as i64;
    let y1 = PACEJKA_LUT[idx + 1] as i64;
    let interp = y0 + (((y1 - y0) * frac) >> 10);
    UnitFixed::from_bits(saturate_i64_to_i32(interp))
}

/// Evaluate biome-keyed Pacejka-lite tire grip coefficient (`I2F30` in `[0, 1]`).
#[inline]
pub const fn pacejka_lite_grip(surface: SurfaceTag, slip: Fixed) -> UnitFixed {
    let profile = tire_surface_profile(surface);
    let abs_slip = slip.saturating_abs();
    let scaled_slip = abs_slip.saturating_mul(profile.slip_stiffness);
    let curve = pacejka_lite_curve(scaled_slip);
    profile.peak_grip.saturating_mul(curve)
}

/// Static geometry and steering role of a single wheel mount on the SxS chassis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WheelConfig {
    /// Suspension upper mount offset from chassis center of mass in body-local `I16F16` space.
    pub local_mount: FxVec3,
    /// Whether this wheel responds to steering yaw input.
    pub steerable: bool,
}

/// Deterministic tuning parameters for the 4-wheel SxS vehicle (`PHYS-05`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SxsConfig {
    /// Underlying `PHYS-04` chassis rigid-body configuration.
    pub chassis: ChassisConfig,
    /// Wheel mounts in canonical order `[FL, FR, RL, RR]`.
    pub wheels: [WheelConfig; WHEEL_COUNT],
    /// Swept-sphere tire radius (`I16F16`).
    pub wheel_radius: Fixed,
    /// Unloaded suspension rest length along chassis `-Y` (`I16F16`).
    pub rest_length: Fixed,
    /// Hard maximum suspension compression (`I16F16`).
    pub max_compression: Fixed,
    /// Compression threshold above which progressive bump stops engage (`I16F16`).
    pub bump_stop_start: Fixed,
    /// Linear spring stiffness `k` (`I16F16`, force per unit compression).
    pub spring_stiffness: Fixed,
    /// Linear damper rate `c` (`I16F16`, force per unit extension velocity).
    pub damper_rate: Fixed,
    /// Additional bump-stop stiffness above `bump_stop_start` (`I16F16`).
    pub bump_stop_stiffness: Fixed,
    /// Hard upper clamp on per-wheel upward suspension force (`I16F16`, `>= 0`).
    pub max_suspension_force: Fixed,
    /// Front-axle anti-roll bar stiffness (`I16F16`).
    pub front_anti_roll: Fixed,
    /// Rear-axle anti-roll bar stiffness (`I16F16`).
    pub rear_anti_roll: Fixed,
    /// Hard clamp on anti-roll bar load transfer per axle (`I16F16`, `>= 0`).
    pub max_anti_roll_force: Fixed,
    /// Minimum `dot(hit.normal, chassis_up)` required to count as wheel ground support (`I2F30`).
    pub min_support_cos: UnitFixed,
    /// Maximum total engine drive torque at full throttle (`I16F16`).
    pub max_drive_torque: Fixed,
    /// Maximum per-wheel service brake torque (`I16F16`).
    pub max_brake_torque: Fixed,
    /// Per-wheel rear handbrake torque (`I16F16`).
    pub handbrake_torque: Fixed,
    /// Inverse rotational inertia of a single wheel (`I16F16`).
    pub inv_wheel_inertia: Fixed,
    /// Hard cap on wheel spin angular velocity (`I16F16` rad/tick).
    pub max_wheel_omega: Fixed,
    /// Reference speed floor (`I16F16`) to keep low-speed slip ratios well-conditioned.
    pub slip_speed_floor: Fixed,
    /// Maximum front wheel steering yaw magnitude in signed BAM (`~30°`).
    pub max_steer_angle_bam: i32,
    /// Maximum steering yaw change per tick in signed BAM (`~3°/tick`).
    pub steer_rate_bam: i32,
}

impl Default for SxsConfig {
    fn default() -> Self {
        let mount_x = Fixed::from_bits(62_259); // 0.95
        let mount_y = Fixed::from_bits(-22_938); // -0.35
        let mount_z = Fixed::from_bits(85_197); // 1.30
        // Keep peak speed and per-iteration depenetration matched so violent impacts
        // against zero-thickness terrain triangles never tunnel past the hull radius.
        let chassis = ChassisConfig {
            max_linear_speed: Fixed::from_bits(78_643), // 1.2 u/tick
            max_depenetration_per_iter: Fixed::ONE,
            ..ChassisConfig::default()
        };
        Self {
            chassis,
            wheels: [
                WheelConfig {
                    local_mount: FxVec3::new(mount_x.saturating_neg(), mount_y, mount_z),
                    steerable: true,
                },
                WheelConfig {
                    local_mount: FxVec3::new(mount_x, mount_y, mount_z),
                    steerable: true,
                },
                WheelConfig {
                    local_mount: FxVec3::new(
                        mount_x.saturating_neg(),
                        mount_y,
                        mount_z.saturating_neg(),
                    ),
                    steerable: false,
                },
                WheelConfig {
                    local_mount: FxVec3::new(mount_x, mount_y, mount_z.saturating_neg()),
                    steerable: false,
                },
            ],
            wheel_radius: Fixed::from_bits(26_214),    // 0.40
            rest_length: Fixed::from_bits(39_322),     // 0.60
            max_compression: Fixed::from_bits(36_700), // 0.56
            bump_stop_start: Fixed::from_bits(31_457), // 0.48
            spring_stiffness: Fixed::from_bits(655),   // ~0.010
            damper_rate: Fixed::from_bits(3_932),      // ~0.060
            bump_stop_stiffness: Fixed::from_bits(5_243), // ~0.080
            max_suspension_force: Fixed::from_bits(3_932), // ~0.060
            front_anti_roll: Fixed::from_bits(262),    // ~0.004
            rear_anti_roll: Fixed::from_bits(262),     // ~0.004
            max_anti_roll_force: Fixed::from_bits(983), // ~0.015
            min_support_cos: UnitFixed::saturating_from_ratio(1, 4),
            max_drive_torque: Fixed::from_bits(393), // ~0.006
            max_brake_torque: Fixed::from_bits(524), // ~0.008
            handbrake_torque: Fixed::from_bits(655), // ~0.010
            inv_wheel_inertia: Fixed::from_int(2),
            max_wheel_omega: Fixed::from_int(4),
            slip_speed_floor: Fixed::from_bits(2_048), // 0.03125
            max_steer_angle_bam: 357_913_941,          // ~30 deg
            steer_rate_bam: 35_791_394,                // ~3 deg/tick
        }
    }
}

/// 16-byte zero-padding POD control input for one SxS simulation tick.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
pub struct SxsInput {
    /// Throttle command in `[-1.0, 1.0]` (`I16F16`; negative = reverse).
    pub throttle: i32,
    /// Service brake command in `[0.0, 1.0]` (`I16F16`).
    pub brake: i32,
    /// Steering command in `[-1.0, 1.0]` (`I16F16`; positive = steer right `+X`).
    pub steer: i32,
    /// Requested [`DrivetrainMode`] discriminant (`0 = TwoWd`, `1 = FourWd`, `2 = DiffLock`).
    pub drivetrain: u8,
    /// Rear handbrake flag (`0` = released, non-zero = engaged).
    pub handbrake: u8,
    pub _pad: [u8; 2],
}

const _: () = assert!(core::mem::size_of::<SxsInput>() == 16);

impl SxsInput {
    /// Neutral zero input (4WD, zero throttle/brake/steer, handbrake released).
    pub const ZERO: Self = Self {
        throttle: 0,
        brake: 0,
        steer: 0,
        drivetrain: DrivetrainMode::FourWd as u8,
        handbrake: 0,
        _pad: [0; 2],
    };

    /// Construct a clamped [`SxsInput`].
    #[inline]
    pub const fn new(
        throttle: Fixed,
        brake: Fixed,
        steer: Fixed,
        drivetrain: DrivetrainMode,
        handbrake: bool,
    ) -> Self {
        Self {
            throttle: throttle
                .clamp(Fixed::ONE.saturating_neg(), Fixed::ONE)
                .to_bits(),
            brake: brake.clamp(Fixed::ZERO, Fixed::ONE).to_bits(),
            steer: steer
                .clamp(Fixed::ONE.saturating_neg(), Fixed::ONE)
                .to_bits(),
            drivetrain: drivetrain.to_u8(),
            handbrake: if handbrake { 1 } else { 0 },
            _pad: [0; 2],
        }
    }

    #[inline]
    pub const fn drivetrain_mode(self) -> DrivetrainMode {
        match DrivetrainMode::from_u8(self.drivetrain) {
            Some(m) => m,
            None => DrivetrainMode::FourWd,
        }
    }
}

/// 28-byte zero-padding POD simulation state for a single SxS wheel.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
pub struct WheelState {
    /// Current suspension compression (`I16F16`, `[0, max_compression]`).
    pub compression: i32,
    /// Current hub travel distance from mount along chassis `-Y` (`I16F16`, `[0, rest_length]`).
    pub hub_travel: i32,
    /// Wheel spin angular velocity (`I16F16`, rad/tick).
    pub angular_velocity: i32,
    /// Accumulated wheel spin angle (`u32` BAM).
    pub spin_angle: u32,
    /// Current steering yaw (`u32` BAM).
    pub steer_yaw: u32,
    /// Applied upward normal suspension force (`I16F16`, `[0, max_suspension_force]`).
    pub normal_load: i32,
    /// Grounded flag (`0` = airborne, `1` = grounded).
    pub grounded: u8,
    /// Contacted [`SurfaceTag`] discriminant (`0..=6`).
    pub surface: u8,
    pub _pad: [u8; 2],
}

const _: () = assert!(core::mem::size_of::<WheelState>() == 28);

/// 16-byte read-only derived visual articulation for a single wheel hub.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct WheelArticulation {
    /// Suspension hub travel from mount along local `-Y` (`I16F16`).
    pub hub_travel: Fixed,
    /// Wheel steering yaw around chassis local `+Y` (`Angle` BAM).
    pub steer_yaw: Angle,
    /// Accumulated wheel spin rotation (`Angle` BAM).
    pub spin_angle: Angle,
    /// Whether the tire is currently grounded (`0` or `1`).
    pub grounded: u8,
    /// Contacted surface tag discriminant (`0..=6`).
    pub surface: u8,
    pub _pad: [u8; 2],
}

const _: () = assert!(core::mem::size_of::<WheelArticulation>() == 16);

/// Read-only derived visual articulation readout for all 4 SxS wheels.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SxsVisualReadout {
    pub wheels: [WheelArticulation; WHEEL_COUNT],
}

const _: () = assert!(core::mem::size_of::<SxsVisualReadout>() == 64);

/// 192-byte zero-padding POD 4-wheel SxS simulation state directly embeddable inside `World`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Pod, Zeroable)]
pub struct SxsState {
    /// Underlying `PHYS-04` single-rigid-body chassis state (72 bytes).
    pub chassis: ChassisState,
    /// Per-wheel simulation states `[FL, FR, RL, RR]` (112 bytes).
    pub wheels: [WheelState; WHEEL_COUNT],
    /// Current front steering angle in signed BAM (`i32`).
    pub steer_angle_bits: i32,
    /// Active [`DrivetrainMode`] discriminant (`0..=2`).
    pub drivetrain_mode: u8,
    pub _pad: [u8; 3],
}

const _: () = assert!(core::mem::size_of::<SxsState>() == 192);

impl Default for SxsState {
    fn default() -> Self {
        Self::at(WorldVec3::ZERO, FxQuat::IDENTITY)
    }
}

impl SxsState {
    /// Construct a fresh [`SxsState`] at `position` (`I48F16`) and `orientation` (`I2F30`).
    pub const fn at(position: WorldVec3, orientation: FxQuat) -> Self {
        let rest_travel = 39_322; // matches SxsConfig::default().rest_length
        let wheel = WheelState {
            compression: 0,
            hub_travel: rest_travel,
            angular_velocity: 0,
            spin_angle: 0,
            steer_yaw: 0,
            normal_load: 0,
            grounded: 0,
            surface: SurfaceTag::Ground as u8,
            _pad: [0; 2],
        };
        Self {
            chassis: ChassisState::at(position, orientation),
            wheels: [wheel; WHEEL_COUNT],
            steer_angle_bits: 0,
            drivetrain_mode: DrivetrainMode::FourWd as u8,
            _pad: [0; 3],
        }
    }

    /// Derive read-only visual articulation (`hub_travel`, `steer_yaw`, `spin_angle`) without
    /// mutating simulation state.
    pub const fn visual_readout(&self) -> SxsVisualReadout {
        let mut out = [WheelArticulation {
            hub_travel: Fixed::ZERO,
            steer_yaw: Angle::ZERO,
            spin_angle: Angle::ZERO,
            grounded: 0,
            surface: 0,
            _pad: [0; 2],
        }; WHEEL_COUNT];
        let mut i = 0;
        while i < WHEEL_COUNT {
            let w = self.wheels[i];
            out[i] = WheelArticulation {
                hub_travel: Fixed::from_bits(w.hub_travel),
                steer_yaw: Angle::from_bits(w.steer_yaw),
                spin_angle: Angle::from_bits(w.spin_angle),
                grounded: w.grounded,
                surface: w.surface,
                _pad: [0; 2],
            };
            i += 1;
        }
        SxsVisualReadout { wheels: out }
    }
}

/// Diagnostic summary returned by [`step_sxs`] / [`step_sxs_with_origin`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SxsStepReport {
    pub chassis: ChassisStepReport,
    pub wrench: ChassisWrench,
    pub grounded_wheels: u8,
    pub visual_readout: SxsVisualReadout,
}

/// Compute clamped spring-damper + progressive bump-stop suspension force (`k*comp - c*vel`).
///
/// `ext_velocity` is positive when the wheel is extending away from the chassis and negative
/// when compressing toward the chassis. Result is clamped to `[0, config.max_suspension_force]`.
pub const fn compute_suspension_force(
    compression: Fixed,
    ext_velocity: Fixed,
    config: &SxsConfig,
) -> Fixed {
    let max_f = config.max_suspension_force.max(Fixed::ZERO).to_bits() as i64;
    if max_f == 0 {
        return Fixed::ZERO;
    }
    let comp_raw = compression.max(Fixed::ZERO).to_bits() as i64;
    let max_comp = config.max_compression.max(Fixed::ZERO).to_bits() as i64;
    let comp_clamped = if comp_raw > max_comp {
        max_comp
    } else {
        comp_raw
    };

    let k = config.spring_stiffness.max(Fixed::ZERO).to_bits() as i64;
    let c = config.damper_rate.max(Fixed::ZERO).to_bits() as i64;
    let vel = ext_velocity.to_bits() as i64;

    let spring = (k * comp_clamped) >> Fixed::FRAC_BITS;
    let damper = (c * vel) >> Fixed::FRAC_BITS;
    let base = spring.saturating_sub(damper);

    let bump_start = config.bump_stop_start.max(Fixed::ZERO).to_bits() as i64;
    let bump = if comp_raw > bump_start {
        let excess = comp_raw.saturating_sub(bump_start);
        let kb = config.bump_stop_stiffness.max(Fixed::ZERO).to_bits() as i64;
        kb.saturating_mul(excess) >> Fixed::FRAC_BITS
    } else {
        0
    };

    let total = clamp_i64(base.saturating_add(bump), 0, max_f);
    Fixed::from_bits(saturate_i64_to_i32(total))
}

/// Compute symmetric anti-roll bar load transfer `(left_delta, right_delta)` for one axle.
///
/// When `comp_left > comp_right`, transfers positive upward load to the left wheel and an equal
/// opposite load to the right wheel, clamped to `[-max_force, +max_force]`.
pub const fn compute_anti_roll_forces(
    comp_left: Fixed,
    comp_right: Fixed,
    stiffness: Fixed,
    max_force: Fixed,
) -> (Fixed, Fixed) {
    let cap = max_force.max(Fixed::ZERO).to_bits() as i64;
    let k = stiffness.max(Fixed::ZERO).to_bits() as i64;
    if cap == 0 || k == 0 {
        return (Fixed::ZERO, Fixed::ZERO);
    }
    let diff = (comp_left.to_bits() as i64).saturating_sub(comp_right.to_bits() as i64);
    let raw = diff.saturating_mul(k) >> Fixed::FRAC_BITS;
    let clamped = clamp_i64(raw, -cap, cap);
    let left = Fixed::from_bits(saturate_i64_to_i32(clamped));
    let right = Fixed::from_bits(saturate_i64_to_i32(-clamped));
    (left, right)
}

/// Split `engine_torque` across `[FL, FR, RL, RR]` according to [`DrivetrainMode`].
///
/// - [`DrivetrainMode::TwoWd`]: 0% front, 50%/50% rear.
/// - [`DrivetrainMode::FourWd`]: 25% per wheel across all four wheels.
/// - [`DrivetrainMode::DiffLock`]: transfers drive torque to grounded wheels and adds a bounded
///   speed-equalizing lock torque proportional to `(avg_omega - omega_i)`.
pub const fn compute_drivetrain_torque_split(
    mode: DrivetrainMode,
    engine_torque: Fixed,
    wheel_speeds: [Fixed; WHEEL_COUNT],
    grounded: [bool; WHEEL_COUNT],
) -> [Fixed; WHEEL_COUNT] {
    let t = engine_torque.to_bits() as i64;
    match mode {
        DrivetrainMode::TwoWd => {
            let half = Fixed::from_bits(saturate_i64_to_i32(t / 2));
            [Fixed::ZERO, Fixed::ZERO, half, half]
        }
        DrivetrainMode::FourWd => {
            let quarter = Fixed::from_bits(saturate_i64_to_i32(t / 4));
            [quarter; WHEEL_COUNT]
        }
        DrivetrainMode::DiffLock => {
            let mut g_count = 0i64;
            let mut i = 0;
            while i < WHEEL_COUNT {
                if grounded[i] {
                    g_count += 1;
                }
                i += 1;
            }
            let use_all = g_count == 0;
            let active_count = if use_all { 4i64 } else { g_count };

            // Average angular velocity of active wheels.
            let mut sum_omega = 0i64;
            let mut j = 0;
            while j < WHEEL_COUNT {
                if use_all || grounded[j] {
                    sum_omega += wheel_speeds[j].to_bits() as i64;
                }
                j += 1;
            }
            let avg_omega = sum_omega / active_count;

            let base_share = t / active_count;
            // Lock gain = 0.002 (131 raw bits) per rad/tick speed difference.
            const LOCK_GAIN: i64 = 131;
            let lock_cap = {
                let abs_t = t.unsigned_abs() as i64;
                if abs_t > 262 { abs_t } else { 262 }
            };

            let mut out = [Fixed::ZERO; WHEEL_COUNT];
            let mut k = 0;
            while k < WHEEL_COUNT {
                if use_all || grounded[k] {
                    let diff = avg_omega.saturating_sub(wheel_speeds[k].to_bits() as i64);
                    let lock_term = clamp_i64(
                        diff.saturating_mul(LOCK_GAIN) >> Fixed::FRAC_BITS,
                        -lock_cap,
                        lock_cap,
                    );
                    out[k] =
                        Fixed::from_bits(saturate_i64_to_i32(base_share.saturating_add(lock_term)));
                }
                k += 1;
            }
            out
        }
    }
}

/// Advance `state` by one deterministic tick against `broadphase` with `bvh_origin = WorldVec3::ZERO`.
pub fn step_sxs(
    state: &mut SxsState,
    config: &SxsConfig,
    input: &SxsInput,
    broadphase: &DualBroadphase<'_>,
) -> SxsStepReport {
    step_sxs_with_origin(state, config, input, broadphase, WorldVec3::ZERO)
}

#[derive(Clone, Copy)]
struct WheelSample {
    grounded: bool,
    compression: Fixed,
    hub_travel: Fixed,
    normal_load: Fixed,
    contact_arm: FxVec3,
    normal: UnitVec3,
    surface: SurfaceTag,
}

/// Advance `state` by one deterministic tick, rebasing `I48F16` position relative to `bvh_origin`
/// before querying `PHYS-02` `DualBroadphase` and stepping `PHYS-04` `step_chassis_with_origin`.
pub fn step_sxs_with_origin(
    state: &mut SxsState,
    config: &SxsConfig,
    input: &SxsInput,
    broadphase: &DualBroadphase<'_>,
    bvh_origin: WorldVec3,
) -> SxsStepReport {
    let mode = input.drivetrain_mode();
    state.drivetrain_mode = mode.to_u8();

    // 1. Advance steering angle smoothly toward target within [-max_steer_angle_bam, +max_steer_angle_bam].
    let max_steer = config
        .max_steer_angle_bam
        .unsigned_abs()
        .min(i32::MAX as u32) as i64;
    let rate = config.steer_rate_bam.unsigned_abs().min(i32::MAX as u32) as i64;
    let steer_cmd = clamp_i64(
        input.steer as i64,
        -(Fixed::SCALE as i64),
        Fixed::SCALE as i64,
    );
    let target_steer = (steer_cmd * max_steer) >> Fixed::FRAC_BITS;
    let cur_steer = state.steer_angle_bits as i64;
    let steer_delta = clamp_i64(target_steer - cur_steer, -rate, rate);
    let next_steer = clamp_i64(cur_steer + steer_delta, -max_steer, max_steer);
    state.steer_angle_bits = saturate_i64_to_i32(next_steer);

    let pos = state.chassis.position();
    let rot = state.chassis.orientation();
    let chassis_vel = state.chassis.velocity();
    let chassis_omega = state.chassis.angular_velocity();

    let chassis_up = rot.rotate_unit_vec3(UnitVec3::Y);
    let chassis_down = chassis_up.neg();
    let wheel_radius = config.wheel_radius.max(Fixed::from_bits(64));
    let rest_len = config.rest_length.max(Fixed::from_bits(64));
    let max_comp = config.max_compression.max(Fixed::ZERO);
    let max_susp_f = config.max_suspension_force.max(Fixed::ZERO);

    let mut samples = [WheelSample {
        grounded: false,
        compression: Fixed::ZERO,
        hub_travel: rest_len,
        normal_load: Fixed::ZERO,
        contact_arm: FxVec3::ZERO,
        normal: UnitVec3::Y,
        surface: SurfaceTag::Ground,
    }; WHEEL_COUNT];

    // 2. Per-wheel swept-sphere suspension queries & spring-damper forces.
    if let Some(local_pos) = pos.checked_rebase_to_fixed(bvh_origin) {
        let sweep_delta = chassis_down.scale(rest_len);
        let mut wi = 0;
        while wi < WHEEL_COUNT {
            let mount_arm = rot.rotate_vec3(config.wheels[wi].local_mount);
            let mount_local = local_pos.saturating_add(mount_arm);

            if let Some(hit) = broadphase.sweep(Sphere::new(mount_local, wheel_radius), sweep_delta)
            {
                let support_cos = dot_unit_unit(hit.normal, chassis_up);
                if support_cos.to_bits() >= config.min_support_cos.to_bits() {
                    let (travel, raw_comp) = if hit.penetration > Fixed::ZERO {
                        (Fixed::ZERO, rest_len.saturating_add(hit.penetration))
                    } else {
                        let t_len = hit.toi.saturating_mul_fixed(rest_len);
                        (t_len, rest_len.saturating_sub(t_len).max(Fixed::ZERO))
                    };
                    let comp_clamped = raw_comp.min(max_comp);
                    let prev_w = state.wheels[wi];
                    let ext_vel = if prev_w.grounded != 0 {
                        Fixed::from_bits(prev_w.compression).saturating_sub(comp_clamped)
                    } else {
                        let v_mount = chassis_vel.saturating_add(chassis_omega.cross(mount_arm));
                        chassis_up.dot_fx(v_mount)
                    };
                    let normal_load = compute_suspension_force(raw_comp, ext_vel, config);
                    let hub_arm = mount_arm.saturating_add(chassis_down.scale(travel));
                    let contact_arm = hub_arm.saturating_sub(hit.normal.scale(wheel_radius));

                    samples[wi] = WheelSample {
                        grounded: true,
                        compression: comp_clamped,
                        hub_travel: travel.clamp(Fixed::ZERO, rest_len),
                        normal_load,
                        contact_arm,
                        normal: hit.normal,
                        surface: hit.surface,
                    };
                }
            }
            wi += 1;
        }
    }

    // 3. Front & rear axle anti-roll bars.
    apply_axle_anti_roll(
        &mut samples,
        WHEEL_FL,
        WHEEL_FR,
        config.front_anti_roll,
        config.max_anti_roll_force,
        max_susp_f,
    );
    apply_axle_anti_roll(
        &mut samples,
        WHEEL_RL,
        WHEEL_RR,
        config.rear_anti_roll,
        config.max_anti_roll_force,
        max_susp_f,
    );

    // 4. Drivetrain torque split (`2WD / 4WD / DiffLock`).
    let throttle_clamped =
        Fixed::from_bits(input.throttle).clamp(Fixed::ONE.saturating_neg(), Fixed::ONE);
    let brake_clamped = Fixed::from_bits(input.brake).clamp(Fixed::ZERO, Fixed::ONE);
    let engine_torque = throttle_clamped.saturating_mul(config.max_drive_torque.max(Fixed::ZERO));
    let wheel_speeds = [
        Fixed::from_bits(state.wheels[0].angular_velocity),
        Fixed::from_bits(state.wheels[1].angular_velocity),
        Fixed::from_bits(state.wheels[2].angular_velocity),
        Fixed::from_bits(state.wheels[3].angular_velocity),
    ];
    let grounded_flags = [
        samples[0].grounded,
        samples[1].grounded,
        samples[2].grounded,
        samples[3].grounded,
    ];
    let drive_torques =
        compute_drivetrain_torque_split(mode, engine_torque, wheel_speeds, grounded_flags);

    // 5. Tire forces (Pacejka-lite biome LUT + friction-circle clamp) & wheel spin integration.
    let mut net_force = FxVec3::ZERO;
    let mut net_torque_q32 = [0i64; 3];
    let mut grounded_count = 0u8;

    let inv_wheel_i = config.inv_wheel_inertia.max(Fixed::ZERO);
    let max_omega = config.max_wheel_omega.max(Fixed::ZERO);
    let speed_floor = config.slip_speed_floor.max(Fixed::from_bits(64));

    let mut wi = 0;
    while wi < WHEEL_COUNT {
        let s = samples[wi];
        let steer_yaw_u32 = if config.wheels[wi].steerable {
            state.steer_angle_bits.cast_unsigned()
        } else {
            0u32
        };
        let steer_angle = Angle::from_bits(steer_yaw_u32);
        let mut omega = Fixed::from_bits(state.wheels[wi].angular_velocity);

        let is_rear = wi >= WHEEL_RL;
        let handbrake_on = is_rear && input.handbrake != 0;
        let brake_t = brake_clamped
            .saturating_mul(config.max_brake_torque.max(Fixed::ZERO))
            .saturating_add(if handbrake_on {
                config.handbrake_torque.max(Fixed::ZERO)
            } else {
                Fixed::ZERO
            });

        let mut tau_ground = Fixed::ZERO;

        if s.grounded {
            grounded_count = grounded_count.saturating_add(1);

            // Suspension normal force along contact normal (or chassis up projected).
            let f_normal = s.normal.scale(s.normal_load);
            net_force = net_force.saturating_add(f_normal);
            accum_cross_q32(&mut net_torque_q32, s.contact_arm, f_normal);

            // Wheel forward & right basis vectors in contact tangent plane.
            // Positive steer_yaw rotates +Z toward +X (right turn): rotation around -Y or +Y.
            // Right-handed +Y rotation by -steer_angle maps +Z -> (+sin, 0, +cos).
            let local_steer_q = FxQuat::from_rotation_y(Angle::ZERO.wrapping_sub(steer_angle));
            let wheel_q = rot.mul(local_steer_q).normalized();
            let raw_fwd = wheel_q.rotate_unit_vec3(UnitVec3::Z);
            let raw_right = wheel_q.rotate_unit_vec3(UnitVec3::X);

            let w_fwd = project_unit_onto_plane(raw_fwd, s.normal).unwrap_or(raw_fwd);
            let w_right = project_unit_onto_plane(raw_right, s.normal).unwrap_or(raw_right);

            let v_contact = chassis_vel.saturating_add(chassis_omega.cross(s.contact_arm));
            let v_long = w_fwd.dot_fx(v_contact);
            let v_lat = w_right.dot_fx(v_contact);

            // Apply drive torque tentatively to rim speed for responsive acceleration from rest.
            let omega_pre = if handbrake_on {
                Fixed::ZERO
            } else {
                omega
                    .saturating_add(drive_torques[wi].saturating_mul(inv_wheel_i))
                    .clamp(max_omega.saturating_neg(), max_omega)
            };
            let v_rim = omega_pre.saturating_mul(wheel_radius);

            let v_ref = v_long
                .saturating_abs()
                .max(v_rim.saturating_abs())
                .max(speed_floor);

            let s_long = div_q16_clamped_unit(v_rim.saturating_sub(v_long), v_ref);
            let s_lat = div_q16_clamped_unit(v_lat.saturating_neg(), v_ref);

            let slip_sq = (s_long.to_bits() as i64) * (s_long.to_bits() as i64)
                + (s_lat.to_bits() as i64) * (s_lat.to_bits() as i64);
            let s_mag_bits = isqrt_u64(slip_sq.cast_unsigned());
            let s_mag =
                Fixed::from_bits(saturate_u64_to_i32(u64::from(s_mag_bits))).min(Fixed::ONE);

            let profile = tire_surface_profile(s.surface);
            let mu = pacejka_lite_grip(s.surface, s_mag);
            let f_max = mu.saturating_mul_fixed(s.normal_load);

            let (mut f_long, f_lat) = if s_mag_bits > 0 && f_max > Fixed::ZERO {
                let fl =
                    ((f_max.to_bits() as i64) * (s_long.to_bits() as i64)) / (s_mag_bits as i64);
                let fa =
                    ((f_max.to_bits() as i64) * (s_lat.to_bits() as i64)) / (s_mag_bits as i64);
                (
                    Fixed::from_bits(saturate_i64_to_i32(fl)),
                    Fixed::from_bits(saturate_i64_to_i32(fa)),
                )
            } else {
                (Fixed::ZERO, Fixed::ZERO)
            };

            // Add rolling resistance opposing longitudinal velocity, capped within peak friction.
            if v_long.to_bits() != 0 && s.normal_load > Fixed::ZERO {
                let roll_f = profile
                    .rolling_resistance
                    .saturating_mul_fixed(s.normal_load)
                    .min(v_long.saturating_abs());
                if v_long.to_bits() > 0 {
                    f_long = f_long.saturating_sub(roll_f);
                } else {
                    f_long = f_long.saturating_add(roll_f);
                }
            }

            // Hard friction-circle clamp against peak biome grip * normal_load.
            let peak_cap = profile.peak_grip.saturating_mul_fixed(s.normal_load);
            let (f_long_c, f_lat_c) = clamp_2d_circle(f_long, f_lat, peak_cap);

            let f_tire = w_fwd.scale(f_long_c).saturating_add(w_right.scale(f_lat_c));
            net_force = net_force.saturating_add(f_tire);
            accum_cross_q32(&mut net_torque_q32, s.contact_arm, f_tire);

            tau_ground = f_long_c.saturating_mul(wheel_radius);
        }

        // Integrate wheel spin angular velocity & wrapping BAM spin angle.
        if handbrake_on {
            omega = Fixed::ZERO;
        } else {
            let net_wheel_t = drive_torques[wi].saturating_sub(tau_ground);
            omega = omega.saturating_add(net_wheel_t.saturating_mul(inv_wheel_i));
            // Apply braking toward zero without reversing spin direction.
            if brake_t > Fixed::ZERO && omega.to_bits() != 0 {
                let decel = brake_t.saturating_mul(inv_wheel_i);
                if omega.saturating_abs() <= decel {
                    omega = Fixed::ZERO;
                } else if omega.to_bits() > 0 {
                    omega = omega.saturating_sub(decel);
                } else {
                    omega = omega.saturating_add(decel);
                }
            }
            // Mild aerodynamic/bearing spin damping when airborne.
            if !s.grounded && omega.to_bits() != 0 {
                let drag = Fixed::from_bits(omega.to_bits() >> 6);
                omega = omega.saturating_sub(drag);
            }
            omega = omega.clamp(max_omega.saturating_neg(), max_omega);
        }

        let spin_delta = signed_rad_to_bam(omega);
        let next_spin = state.wheels[wi].spin_angle.wrapping_add(spin_delta);

        state.wheels[wi] = WheelState {
            compression: s.compression.to_bits(),
            hub_travel: s.hub_travel.to_bits(),
            angular_velocity: omega.to_bits(),
            spin_angle: next_spin,
            steer_yaw: steer_yaw_u32,
            normal_load: s.normal_load.to_bits(),
            grounded: if s.grounded { 1 } else { 0 },
            surface: s.surface.to_u8(),
            _pad: [0; 2],
        };

        wi += 1;
    }

    // 6. Step underlying PHYS-04 single-rigid-body chassis with accumulated suspension + tire wrench.
    let net_torque = FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32(div_toward_zero_pow2(
            net_torque_q32[0],
            Fixed::FRAC_BITS,
        ))),
        Fixed::from_bits(saturate_i64_to_i32(div_toward_zero_pow2(
            net_torque_q32[1],
            Fixed::FRAC_BITS,
        ))),
        Fixed::from_bits(saturate_i64_to_i32(div_toward_zero_pow2(
            net_torque_q32[2],
            Fixed::FRAC_BITS,
        ))),
    );
    let wrench = ChassisWrench::new(net_force, net_torque);
    let chassis_report = step_chassis_with_origin(
        &mut state.chassis,
        &config.chassis,
        &wrench,
        broadphase,
        bvh_origin,
    );

    SxsStepReport {
        chassis: chassis_report,
        wrench,
        grounded_wheels: grounded_count,
        visual_readout: state.visual_readout(),
    }
}

fn apply_axle_anti_roll(
    samples: &mut [WheelSample; WHEEL_COUNT],
    left_idx: usize,
    right_idx: usize,
    stiffness: Fixed,
    max_arb: Fixed,
    max_susp: Fixed,
) {
    if !samples[left_idx].grounded && !samples[right_idx].grounded {
        return;
    }
    let (arb_l, arb_r) = compute_anti_roll_forces(
        samples[left_idx].compression,
        samples[right_idx].compression,
        stiffness,
        max_arb,
    );
    if samples[left_idx].grounded {
        samples[left_idx].normal_load = samples[left_idx]
            .normal_load
            .saturating_add(arb_l)
            .clamp(Fixed::ZERO, max_susp);
    }
    if samples[right_idx].grounded {
        samples[right_idx].normal_load = samples[right_idx]
            .normal_load
            .saturating_add(arb_r)
            .clamp(Fixed::ZERO, max_susp);
    }
}

#[inline]
const fn dot_unit_unit(a: UnitVec3, b: UnitVec3) -> UnitFixed {
    let ax = a.x().to_bits() as i64;
    let ay = a.y().to_bits() as i64;
    let az = a.z().to_bits() as i64;
    let bx = b.x().to_bits() as i64;
    let by = b.y().to_bits() as i64;
    let bz = b.z().to_bits() as i64;
    let sum = (ax * bx + ay * by + az * bz) >> UnitFixed::FRAC_BITS;
    UnitFixed::from_bits(saturate_i64_to_i32(sum)).clamp_unit()
}

#[inline]
const fn project_unit_onto_plane(dir: UnitVec3, normal: UnitVec3) -> Option<UnitVec3> {
    let d = dot_unit_unit(dir, normal);
    let px = (dir.x().to_bits() as i64)
        - (((d.to_bits() as i64) * (normal.x().to_bits() as i64)) >> UnitFixed::FRAC_BITS);
    let py = (dir.y().to_bits() as i64)
        - (((d.to_bits() as i64) * (normal.y().to_bits() as i64)) >> UnitFixed::FRAC_BITS);
    let pz = (dir.z().to_bits() as i64)
        - (((d.to_bits() as i64) * (normal.z().to_bits() as i64)) >> UnitFixed::FRAC_BITS);
    // Shift down from Q30 to Q16 for UnitVec3::from_fx_vec3.
    let v = FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32(px >> 14)),
        Fixed::from_bits(saturate_i64_to_i32(py >> 14)),
        Fixed::from_bits(saturate_i64_to_i32(pz >> 14)),
    );
    UnitVec3::from_fx_vec3(v)
}

#[inline]
const fn div_q16_clamped_unit(num: Fixed, den: Fixed) -> Fixed {
    let d = den.to_bits() as i64;
    if d <= 0 {
        return Fixed::ZERO;
    }
    let q = ((num.to_bits() as i64) << Fixed::FRAC_BITS) / d;
    let clamped = clamp_i64(q, -(Fixed::SCALE as i64), Fixed::SCALE as i64);
    Fixed::from_bits(saturate_i64_to_i32(clamped))
}

#[inline]
const fn clamp_2d_circle(x: Fixed, y: Fixed, max_mag: Fixed) -> (Fixed, Fixed) {
    let cap = max_mag.max(Fixed::ZERO).to_bits() as i64;
    if cap == 0 {
        return (Fixed::ZERO, Fixed::ZERO);
    }
    let xi = x.to_bits() as i64;
    let yi = y.to_bits() as i64;
    let mag_sq = xi.unsigned_abs() * xi.unsigned_abs() + yi.unsigned_abs() * yi.unsigned_abs();
    let cap_u = cap.cast_unsigned();
    if mag_sq <= cap_u * cap_u {
        return (x, y);
    }
    let mag = isqrt_u64(mag_sq) as i64;
    if mag <= 0 {
        return (Fixed::ZERO, Fixed::ZERO);
    }
    let sx = (xi * cap) / mag;
    let sy = (yi * cap) / mag;
    (
        Fixed::from_bits(saturate_i64_to_i32(sx)),
        Fixed::from_bits(saturate_i64_to_i32(sy)),
    )
}

#[inline]
const fn signed_rad_to_bam(omega: Fixed) -> u32 {
    let bits = omega.to_bits();
    let abs_u64 = bits.unsigned_abs() as u64;
    let bam_u64 = (abs_u64 * RAD_TO_BAM_SCALE) >> Fixed::FRAC_BITS;
    let mag = truncate_u64_to_u32(bam_u64);
    if bits < 0 {
        0u32.wrapping_sub(mag)
    } else {
        mag
    }
}

#[inline]
fn accum_cross_q32(acc: &mut [i64; 3], r: FxVec3, f: FxVec3) {
    let rx = r.x.to_bits() as i64;
    let ry = r.y.to_bits() as i64;
    let rz = r.z.to_bits() as i64;
    let fx = f.x.to_bits() as i64;
    let fy = f.y.to_bits() as i64;
    let fz = f.z.to_bits() as i64;
    acc[0] = acc[0].saturating_add(ry.saturating_mul(fz).saturating_sub(rz.saturating_mul(fy)));
    acc[1] = acc[1].saturating_add(rz.saturating_mul(fx).saturating_sub(rx.saturating_mul(fz)));
    acc[2] = acc[2].saturating_add(rx.saturating_mul(fy).saturating_sub(ry.saturating_mul(fx)));
}

#[inline]
const fn div_toward_zero_pow2(v: i64, shift: u32) -> i64 {
    let mag = (v.unsigned_abs() >> shift) as i64;
    if v < 0 { -mag } else { mag }
}

#[inline]
const fn clamp_i64(v: i64, lo: i64, hi: i64) -> i64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

#[inline]
const fn saturate_i64_to_i32(v: i64) -> i32 {
    let clamped = clamp_i64(v, i32::MIN as i64, i32::MAX as i64);
    let b = clamped.to_le_bytes();
    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

#[inline]
const fn saturate_u64_to_i32(v: u64) -> i32 {
    let clamped = if v > i32::MAX as u64 {
        i32::MAX as u64
    } else {
        v
    };
    let b = clamped.to_le_bytes();
    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

#[inline]
const fn truncate_u64_to_u32(v: u64) -> u32 {
    let b = v.to_le_bytes();
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
