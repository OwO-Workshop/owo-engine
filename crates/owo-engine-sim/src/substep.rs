//! Physics sub-step rate validation (`60 Hz` vs. `120 Hz`), locked `FIXED_DT` contract,
//! and 1,000,000-tick cross-target SxS parity soak (`PHYS-06`).
//!
//! Zero floats, zero `i128`, zero `HashMap`/`HashSet`, zero per-tick heap allocations;
//! bit-identical across native (`aarch64-macos`, `x86_64-linux`) and `wasm32-unknown-unknown`.

use core::fmt;

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{Fixed, FxQuat, FxVec3, UnitFixed, WorldCoord, WorldVec3};

use crate::{
    ChassisConfig, DrivetrainMode, DualBroadphase, SimDriver, SimError, SimHeader, StaticBvh,
    SurfaceTag, SxsConfig, SxsInput, SxsState, SxsStepReport, Triangle, WHEEL_COUNT, World,
    step_sxs,
};

/// `1/60 s` represented in `I16F16` (`round(65536 / 60) = 1092`).
pub const FIXED_DT_60HZ: Fixed = Fixed::from_bits(1_092);

/// `1/120 s` represented in `I16F16` (`round(65536 / 120) = 546`, exact half of `FIXED_DT_60HZ`).
pub const FIXED_DT_120HZ: Fixed = Fixed::from_bits(546);

/// Hard upper bound on fixed sub-steps executed per host/WASM render frame (spiral-of-death cap).
pub const MAX_SUBSTEPS_PER_FRAME: u8 = 8;

/// Locked production physics sub-step rate (see `docs/adr/0002-physics-substep-rate.md`).
pub const LOCKED_SUBSTEP_RATE: SubstepRate = SubstepRate::Hz60;

/// Locked fixed simulation tick rate in Hz.
pub const FIXED_DT_HZ: u16 = LOCKED_SUBSTEP_RATE.hz();

/// Locked fixed simulation delta time (`I16F16` seconds).
pub const FIXED_DT: Fixed = LOCKED_SUBSTEP_RATE.dt_fixed();

/// Canonical 1,000,000-tick cross-target soak length (`PHYS-06`).
pub const PHYS06_SOAK_DEFAULT_TICKS: u64 = 1_000_000;

/// Canonical seed for the `PHYS-06` 1M-tick mixed-terrain SxS soak (`"PHYS06SK"`).
pub const PHYS06_SOAK_SEED: u64 = 0x5048_5953_3036_534B;

/// Canonical 32-byte `map_hash` for the `PHYS-06` mixed-terrain soak arena.
const PHYS06_SOAK_MAP_HASH: [u8; 32] = [
    0x50, 0x48, 0x59, 0x53, 0x30, 0x36, 0x53, 0x4f, 0x41, 0x4b, 0x4d, 0x41, 0x50, 0x56, 0x31, 0x00,
    0x6f, 0x77, 0x6f, 0x5f, 0x73, 0x78, 0x73, 0x5f, 0x31, 0x6d, 0x5f, 0x73, 0x6f, 0x61, 0x6b, 0x06,
];

/// Supported fixed physics sub-step rate profiles for `PHYS-06`.
#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubstepRate {
    /// 60 Hz fixed sub-stepping (1 sub-step per 60 Hz frame, `dt = 1092 / 65536 s`).
    Hz60 = 60,
    /// 120 Hz fixed sub-stepping (2 sub-steps per 60 Hz frame, `dt = 546 / 65536 s`).
    Hz120 = 120,
}

impl SubstepRate {
    /// Tick rate in Hz (`60` or `120`).
    #[inline]
    pub const fn hz(self) -> u16 {
        self as u16
    }

    /// Number of physics sub-steps executed per `60 Hz` frame (`1` or `2`).
    #[inline]
    pub const fn substeps_per_60hz_frame(self) -> u8 {
        match self {
            Self::Hz60 => 1,
            Self::Hz120 => 2,
        }
    }

    /// Fixed delta time per sub-step in `I16F16` seconds.
    #[inline]
    pub const fn dt_fixed(self) -> Fixed {
        match self {
            Self::Hz60 => FIXED_DT_60HZ,
            Self::Hz120 => FIXED_DT_120HZ,
        }
    }

    /// Fixed delta time per sub-step in whole microseconds (`16_667` or `8_333`).
    #[inline]
    pub const fn dt_micros(self) -> u32 {
        match self {
            Self::Hz60 => 16_667,
            Self::Hz120 => 8_333,
        }
    }

    /// Parse a validated [`SubstepRate`] from Hz (`60` or `120`).
    #[inline]
    pub const fn from_hz(hz: u16) -> Result<Self, TimestepError> {
        match hz {
            60 => Ok(Self::Hz60),
            120 => Ok(Self::Hz120),
            other => Err(TimestepError::UnsupportedRateHz(other)),
        }
    }
}

/// Validation errors for [`SubstepRate`] and [`TimestepConfig`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimestepError {
    /// Tick rate Hz is neither `60` nor `120`.
    UnsupportedRateHz(u16),
    /// `max_substeps_per_frame` is smaller than one 60 Hz frame's sub-step count.
    MaxSubstepsTooSmall {
        rate_hz: u16,
        min_required: u8,
        actual: u8,
    },
    /// `max_substeps_per_frame` exceeds [`MAX_SUBSTEPS_PER_FRAME`].
    MaxSubstepsExceedsLimit { max_allowed: u8, actual: u8 },
    /// `accumulator_clamp_us` is smaller than one sub-step duration.
    AccumulatorClampTooSmall { min_micros: u32, actual_micros: u32 },
}

impl fmt::Display for TimestepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::UnsupportedRateHz(hz) => {
                write!(
                    f,
                    "unsupported physics substep rate {hz} Hz (expected 60 or 120)"
                )
            }
            Self::MaxSubstepsTooSmall {
                rate_hz,
                min_required,
                actual,
            } => write!(
                f,
                "max_substeps_per_frame {actual} is below minimum {min_required} for {rate_hz} Hz"
            ),
            Self::MaxSubstepsExceedsLimit {
                max_allowed,
                actual,
            } => write!(
                f,
                "max_substeps_per_frame {actual} exceeds hard limit {max_allowed}"
            ),
            Self::AccumulatorClampTooSmall {
                min_micros,
                actual_micros,
            } => write!(
                f,
                "accumulator_clamp_us {actual_micros} is below one sub-step ({min_micros} us)"
            ),
        }
    }
}

impl core::error::Error for TimestepError {}

/// Validated zero-float fixed-timestep accumulator configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimestepConfig {
    rate: SubstepRate,
    max_substeps_per_frame: u8,
    accumulator_clamp_us: u32,
}

impl TimestepConfig {
    /// Construct and validate a [`TimestepConfig`].
    pub const fn try_new(
        rate: SubstepRate,
        max_substeps_per_frame: u8,
        accumulator_clamp_us: u32,
    ) -> Result<Self, TimestepError> {
        let min_steps = rate.substeps_per_60hz_frame();
        if max_substeps_per_frame < min_steps {
            return Err(TimestepError::MaxSubstepsTooSmall {
                rate_hz: rate.hz(),
                min_required: min_steps,
                actual: max_substeps_per_frame,
            });
        }
        if max_substeps_per_frame > MAX_SUBSTEPS_PER_FRAME {
            return Err(TimestepError::MaxSubstepsExceedsLimit {
                max_allowed: MAX_SUBSTEPS_PER_FRAME,
                actual: max_substeps_per_frame,
            });
        }
        let min_us = rate.dt_micros();
        if accumulator_clamp_us < min_us {
            return Err(TimestepError::AccumulatorClampTooSmall {
                min_micros: min_us,
                actual_micros: accumulator_clamp_us,
            });
        }
        Ok(Self {
            rate,
            max_substeps_per_frame,
            accumulator_clamp_us,
        })
    }

    /// Canonical validated configuration for a given [`SubstepRate`].
    ///
    /// Caps spiral-of-death catchup at 4× the 60 Hz frame sub-step budget (`4` at 60 Hz, `8` at 120 Hz)
    /// and clamps accumulated host time to `100_000 us` (`100 ms`).
    #[inline]
    pub const fn for_rate(rate: SubstepRate) -> Self {
        let max_steps = rate.substeps_per_60hz_frame() * 4;
        Self {
            rate,
            max_substeps_per_frame: max_steps,
            accumulator_clamp_us: 100_000,
        }
    }

    /// Locked production timestep configuration (`LOCKED_SUBSTEP_RATE`).
    #[inline]
    pub const fn locked() -> Self {
        Self::for_rate(LOCKED_SUBSTEP_RATE)
    }

    #[inline]
    pub const fn rate(self) -> SubstepRate {
        self.rate
    }

    #[inline]
    pub const fn dt_fixed(self) -> Fixed {
        self.rate.dt_fixed()
    }

    #[inline]
    pub const fn dt_micros(self) -> u32 {
        self.rate.dt_micros()
    }

    #[inline]
    pub const fn max_substeps_per_frame(self) -> u8 {
        self.max_substeps_per_frame
    }

    #[inline]
    pub const fn accumulator_clamp_us(self) -> u32 {
        self.accumulator_clamp_us
    }

    /// Deterministically advance an integer microsecond accumulator by `frame_dt_us`.
    ///
    /// Returns `(substeps_to_run, remaining_accum_us)` with spiral-of-death clamping.
    pub const fn accumulate_substeps(self, accum_us: u32, frame_dt_us: u32) -> (u8, u32) {
        let clamped = {
            let sum = accum_us.saturating_add(frame_dt_us);
            if sum > self.accumulator_clamp_us {
                self.accumulator_clamp_us
            } else {
                sum
            }
        };
        let dt = self.rate.dt_micros();
        let mut rem = clamped;
        let mut steps = 0u8;
        while rem >= dt && steps < self.max_substeps_per_frame {
            rem -= dt;
            steps += 1;
        }
        (steps, rem)
    }
}

/// Round-to-nearest integer division for non-negative `i32` fixed-point raw bits.
#[inline]
const fn scale_fixed_div(v: Fixed, denom: i32) -> Fixed {
    let bits = v.to_bits();
    let half = denom / 2;
    let scaled = if bits >= 0 {
        bits.saturating_add(half) / denom
    } else {
        bits.saturating_sub(half) / denom
    };
    Fixed::from_bits(scaled)
}

#[inline]
const fn scale_unit_div(v: UnitFixed, denom: i32) -> UnitFixed {
    let bits = v.to_bits();
    let half = denom / 2;
    UnitFixed::from_bits(bits.saturating_add(half) / denom)
}

/// Derive a physically matched [`SxsConfig`] for `rate` (`60 Hz` or `120 Hz`).
///
/// - `SubstepRate::Hz60` returns `SxsConfig::default()` verbatim (100% `PHYS-05` compatibility).
/// - `SubstepRate::Hz120` scales per-tick velocities/rates/damper/damping by `1/2` and
///   per-tick² accelerations/forces/torques by `1/4` so wall-clock response matches `60 Hz`.
pub fn sxs_config_for_rate(rate: SubstepRate) -> SxsConfig {
    let base = SxsConfig::default();
    match rate {
        SubstepRate::Hz60 => base,
        SubstepRate::Hz120 => {
            let chassis = ChassisConfig {
                gravity: scale_fixed_div(base.chassis.gravity, 4),
                linear_damping: scale_unit_div(base.chassis.linear_damping, 2),
                angular_damping: scale_unit_div(base.chassis.angular_damping, 2),
                max_gyro_accel: scale_fixed_div(base.chassis.max_gyro_accel, 2),
                max_linear_speed: scale_fixed_div(base.chassis.max_linear_speed, 2),
                max_angular_speed: scale_fixed_div(base.chassis.max_angular_speed, 2),
                restitution_velocity_threshold: scale_fixed_div(
                    base.chassis.restitution_velocity_threshold,
                    2,
                ),
                linear_sleep_speed: scale_fixed_div(base.chassis.linear_sleep_speed, 2),
                angular_sleep_speed: scale_fixed_div(base.chassis.angular_sleep_speed, 2),
                ..base.chassis
            };
            SxsConfig {
                chassis,
                spring_stiffness: scale_fixed_div(base.spring_stiffness, 4),
                damper_rate: scale_fixed_div(base.damper_rate, 2),
                bump_stop_stiffness: scale_fixed_div(base.bump_stop_stiffness, 4),
                max_suspension_force: scale_fixed_div(base.max_suspension_force, 4),
                front_anti_roll: scale_fixed_div(base.front_anti_roll, 4),
                rear_anti_roll: scale_fixed_div(base.rear_anti_roll, 4),
                max_anti_roll_force: scale_fixed_div(base.max_anti_roll_force, 4),
                max_drive_torque: scale_fixed_div(base.max_drive_torque, 4),
                max_brake_torque: scale_fixed_div(base.max_brake_torque, 4),
                max_wheel_omega: scale_fixed_div(base.max_wheel_omega, 2),
                slip_speed_floor: scale_fixed_div(base.slip_speed_floor, 2),
                steer_rate_bam: base.steer_rate_bam / 2,
                ..base
            }
        }
    }
}

/// Advance `state` by one `60 Hz` frame using `rate.substeps_per_60hz_frame()` fixed sub-steps.
pub fn step_sxs_frame(
    state: &mut SxsState,
    config: &SxsConfig,
    input: &SxsInput,
    broadphase: &DualBroadphase<'_>,
    rate: SubstepRate,
) -> SxsStepReport {
    let substeps = rate.substeps_per_60hz_frame();
    let mut last = step_sxs(state, config, input, broadphase);
    let mut i = 1u8;
    while i < substeps {
        last = step_sxs(state, config, input, broadphase);
        i += 1;
    }
    last
}

/// Deterministic integer suspension-stability metrics for a single [`SubstepRate`] profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubstepStabilityMetrics {
    pub rate_hz: u16,
    pub substeps_per_frame: u8,
    pub drop_peak_compression_bits: i32,
    pub drop_bump_stop_frames: u32,
    pub drop_peak_rebound_y_bits: i32,
    pub drop_settle_frame: u32,
    pub crawl_z_progress_bits: i32,
    pub crawl_max_force_clamp_frames: u32,
    pub crawl_min_up_y_bits: i32,
    pub jump_peak_compression_bits: i32,
    pub jump_peak_height_bits: i32,
    pub jump_airborne_frames: u32,
    pub invariant_violations: u32,
    pub saturation_faults: u32,
}

fn push_quad(tris: &mut Vec<Triangle>, a: FxVec3, b: FxVec3, c: FxVec3, d: FxVec3, s: SurfaceTag) {
    tris.push(Triangle::new(a, c, b, s));
    tris.push(Triangle::new(a, d, c, s));
}

/// Build a compact, walled 7-biome mixed-terrain arena (`[-48, +48]`) for the `PHYS-06` 1M-tick soak.
pub fn build_phys06_mixed_terrain_bvh() -> StaticBvh {
    let mut tris = Vec::with_capacity(32);
    let r = Fixed::from_int(48);
    let mid = Fixed::ZERO;
    let neg_r = r.saturating_neg();

    // 4 floor quadrants covering Ground, Sand, Mud, and Ice.
    push_quad(
        &mut tris,
        FxVec3::new(neg_r, Fixed::ZERO, neg_r),
        FxVec3::new(mid, Fixed::ZERO, neg_r),
        FxVec3::new(mid, Fixed::ZERO, mid),
        FxVec3::new(neg_r, Fixed::ZERO, mid),
        SurfaceTag::Ground,
    );
    push_quad(
        &mut tris,
        FxVec3::new(mid, Fixed::ZERO, neg_r),
        FxVec3::new(r, Fixed::ZERO, neg_r),
        FxVec3::new(r, Fixed::ZERO, mid),
        FxVec3::new(mid, Fixed::ZERO, mid),
        SurfaceTag::Sand,
    );
    push_quad(
        &mut tris,
        FxVec3::new(neg_r, Fixed::ZERO, mid),
        FxVec3::new(mid, Fixed::ZERO, mid),
        FxVec3::new(mid, Fixed::ZERO, r),
        FxVec3::new(neg_r, Fixed::ZERO, r),
        SurfaceTag::Mud,
    );
    push_quad(
        &mut tris,
        FxVec3::new(mid, Fixed::ZERO, mid),
        FxVec3::new(r, Fixed::ZERO, mid),
        FxVec3::new(r, Fixed::ZERO, r),
        FxVec3::new(mid, Fixed::ZERO, r),
        SurfaceTag::Ice,
    );

    // Interior features covering Rock, Wood, and Snow.
    let w = Fixed::from_int(8);
    let h_rock = Fixed::from_bits(98_304); // 1.5 m
    push_quad(
        &mut tris,
        FxVec3::new(Fixed::from_int(-20), Fixed::ZERO, Fixed::from_int(-8)),
        FxVec3::new(Fixed::from_int(-12), Fixed::ZERO, Fixed::from_int(-8)),
        FxVec3::new(Fixed::from_int(-12), h_rock, Fixed::from_int(6)),
        FxVec3::new(Fixed::from_int(-20), h_rock, Fixed::from_int(6)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut tris,
        FxVec3::new(Fixed::from_int(-20), h_rock, Fixed::from_int(6)),
        FxVec3::new(Fixed::from_int(-12), h_rock, Fixed::from_int(6)),
        FxVec3::new(Fixed::from_int(-12), Fixed::ZERO, Fixed::from_int(20)),
        FxVec3::new(Fixed::from_int(-20), Fixed::ZERO, Fixed::from_int(20)),
        SurfaceTag::Rock,
    );

    // Wood jump ramp (steep launch lip from z = -4..6 rising 0 -> 2.5 m).
    let h_wood = Fixed::from_bits(163_840); // 2.5 m
    push_quad(
        &mut tris,
        FxVec3::new(w, Fixed::ZERO, Fixed::from_int(-4)),
        FxVec3::new(Fixed::from_int(16), Fixed::ZERO, Fixed::from_int(-4)),
        FxVec3::new(Fixed::from_int(16), h_wood, Fixed::from_int(6)),
        FxVec3::new(w, h_wood, Fixed::from_int(6)),
        SurfaceTag::Wood,
    );

    // Snow bank.
    let h_snow = Fixed::from_bits(65_536); // 1.0 m
    push_quad(
        &mut tris,
        FxVec3::new(Fixed::from_int(-8), Fixed::ZERO, Fixed::from_int(16)),
        FxVec3::new(w, Fixed::ZERO, Fixed::from_int(16)),
        FxVec3::new(w, h_snow, Fixed::from_int(28)),
        FxVec3::new(Fixed::from_int(-8), h_snow, Fixed::from_int(28)),
        SurfaceTag::Snow,
    );

    // 4 banked containment walls (36 -> 48 rising to y = 12) so 1M-tick random driving stays inside.
    let inner = Fixed::from_int(36);
    let neg_inner = inner.saturating_neg();
    let wall_h = Fixed::from_int(12);
    // North (+Z) wall
    push_quad(
        &mut tris,
        FxVec3::new(neg_r, Fixed::ZERO, inner),
        FxVec3::new(r, Fixed::ZERO, inner),
        FxVec3::new(r, wall_h, r),
        FxVec3::new(neg_r, wall_h, r),
        SurfaceTag::Rock,
    );
    // South (-Z) wall
    push_quad(
        &mut tris,
        FxVec3::new(r, Fixed::ZERO, neg_inner),
        FxVec3::new(neg_r, Fixed::ZERO, neg_inner),
        FxVec3::new(neg_r, wall_h, neg_r),
        FxVec3::new(r, wall_h, neg_r),
        SurfaceTag::Rock,
    );
    // East (+X) wall
    push_quad(
        &mut tris,
        FxVec3::new(inner, Fixed::ZERO, r),
        FxVec3::new(inner, Fixed::ZERO, neg_r),
        FxVec3::new(r, wall_h, neg_r),
        FxVec3::new(r, wall_h, r),
        SurfaceTag::Rock,
    );
    // West (-X) wall
    push_quad(
        &mut tris,
        FxVec3::new(neg_inner, Fixed::ZERO, neg_r),
        FxVec3::new(neg_inner, Fixed::ZERO, r),
        FxVec3::new(neg_r, wall_h, r),
        FxVec3::new(neg_r, wall_h, neg_r),
        SurfaceTag::Rock,
    );

    StaticBvh::build(&tris).expect("build PHYS-06 mixed terrain BVH")
}

/// Audit one tick of `SxsState` for saturation faults and physics invariant violations
/// inside the `PHYS-06` `±64 m` arena.
///
/// Returns `(saturation_fault, invariant_violation)`.
fn audit_sxs_state(sxs: &SxsState, cfg: &SxsConfig) -> (bool, bool) {
    let mut sat = false;
    let mut inv = false;

    let pos = sxs.chassis.position();
    let vel = sxs.chassis.velocity();
    let ang = sxs.chassis.angular_velocity();

    // Saturation checks: i32::MIN/MAX velocity/omega or out-of-arena position.
    let v_comps = [vel.x, vel.y, vel.z, ang.x, ang.y, ang.z];
    let mut i = 0;
    while i < v_comps.len() {
        let b = v_comps[i].to_bits();
        if b == i32::MIN || b == i32::MAX {
            sat = true;
        }
        i += 1;
    }

    let bound_pos = WorldCoord::from_int(64);
    let bound_neg = WorldCoord::from_int(-64);
    let min_y = WorldCoord::from_int(-2);
    if pos.x > bound_pos
        || pos.x < bound_neg
        || pos.z > bound_pos
        || pos.z < bound_neg
        || pos.y > bound_pos
        || pos.y < min_y
    {
        sat = true;
    }

    // Physics invariants: no floor tunneling, unit quaternion, bounded wheel state.
    if pos.y <= WorldCoord::from_int(-1) {
        inv = true;
    }
    let norm_err = (sxs.chassis.orientation().norm_sq().to_bits() - UnitFixed::ONE.to_bits()).abs();
    if norm_err > 53_687_091 {
        inv = true;
    }

    let max_comp = cfg.max_compression.to_bits();
    let rest_len = cfg.rest_length.to_bits();
    let max_f = cfg.max_suspension_force.to_bits();
    let mut wi = 0;
    while wi < WHEEL_COUNT {
        let w = sxs.wheels[wi];
        if w.angular_velocity == i32::MIN || w.angular_velocity == i32::MAX {
            sat = true;
        }
        if w.compression < 0 || w.compression > max_comp {
            inv = true;
        }
        if w.hub_travel < 0 || w.hub_travel > rest_len {
            inv = true;
        }
        if w.normal_load < 0 || w.normal_load > max_f {
            inv = true;
        }
        wi += 1;
    }

    (sat, inv)
}

/// Run deterministic 60 Hz vs. 120 Hz SxS suspension stability scenarios for `rate`.
pub fn run_substep_stability_bench(rate: SubstepRate) -> SubstepStabilityMetrics {
    let cfg = sxs_config_for_rate(rate);
    let bvh = build_phys06_mixed_terrain_bvh();
    let bp = DualBroadphase::static_only(&bvh);

    let mut invariant_violations = 0u32;
    let mut saturation_faults = 0u32;

    // 1. Hard drop-test from y = 3.0 m onto flat Ground (180 frames = 3.0 s).
    let mut drop_sxs = SxsState::at(
        WorldVec3::new(
            WorldCoord::from_int(-24),
            WorldCoord::from_int(3),
            WorldCoord::from_int(-24),
        ),
        FxQuat::IDENTITY,
    );
    let mut drop_peak_compression_bits = 0i32;
    let mut drop_bump_stop_frames = 0u32;
    let mut drop_peak_rebound_y_bits = 0i32;
    let mut drop_hit_ground = false;
    let mut drop_rebounding = false;
    let mut drop_settle_frame = 180u32;
    let mut settled_streak = 0u32;
    let settle_vel_thresh = if rate == SubstepRate::Hz120 { 64 } else { 128 };

    for frame in 0..180u32 {
        let report = step_sxs_frame(&mut drop_sxs, &cfg, &SxsInput::ZERO, &bp, rate);
        let (sat, inv) = audit_sxs_state(&drop_sxs, &cfg);
        if sat {
            saturation_faults = saturation_faults.saturating_add(1);
        }
        if inv {
            invariant_violations = invariant_violations.saturating_add(1);
        }

        let mut frame_bump = false;
        for w in drop_sxs.wheels {
            if w.compression > drop_peak_compression_bits {
                drop_peak_compression_bits = w.compression;
            }
            if w.compression > cfg.bump_stop_start.to_bits() {
                frame_bump = true;
            }
        }
        if frame_bump {
            drop_bump_stop_frames = drop_bump_stop_frames.saturating_add(1);
        }
        if report.grounded_wheels == 4 {
            drop_hit_ground = true;
        }
        if drop_hit_ground {
            if drop_sxs.chassis.velocity().y >= Fixed::ZERO {
                drop_rebounding = true;
            }
            if drop_rebounding {
                let y_bits = drop_sxs
                    .chassis
                    .position()
                    .y
                    .to_fixed_saturating()
                    .to_bits();
                if y_bits > drop_peak_rebound_y_bits {
                    drop_peak_rebound_y_bits = y_bits;
                }
            }
            if report.grounded_wheels == 4
                && drop_sxs.chassis.velocity().y.to_bits().abs() <= settle_vel_thresh
            {
                settled_streak += 1;
                if settled_streak == 10 && drop_settle_frame == 180 {
                    drop_settle_frame = frame;
                }
            } else {
                settled_streak = 0;
            }
        }
    }

    // 2. Rock-crawl over interior .rock ramp with DiffLock (300 frames = 5.0 s).
    let mut crawl_sxs = SxsState::at(
        WorldVec3::new(
            WorldCoord::from_int(-16),
            WorldCoord::from_fixed(Fixed::from_bits(85_197)), // 1.3 m
            WorldCoord::from_int(-14),
        ),
        FxQuat::IDENTITY,
    );
    let crawl_input = SxsInput::new(
        Fixed::from_bits(52_429), // 0.80 throttle
        Fixed::ZERO,
        Fixed::ZERO,
        DrivetrainMode::DiffLock,
        false,
    );
    let mut crawl_max_force_clamp_frames = 0u32;
    let mut crawl_min_up_y_bits = UnitFixed::ONE.to_bits();
    let start_z = crawl_sxs
        .chassis
        .position()
        .z
        .to_fixed_saturating()
        .to_bits();

    for _ in 0..300u32 {
        let _ = step_sxs_frame(&mut crawl_sxs, &cfg, &crawl_input, &bp, rate);
        let (sat, inv) = audit_sxs_state(&crawl_sxs, &cfg);
        if sat {
            saturation_faults = saturation_faults.saturating_add(1);
        }
        if inv {
            invariant_violations = invariant_violations.saturating_add(1);
        }
        if crawl_sxs
            .wheels
            .iter()
            .any(|w| w.normal_load >= cfg.max_suspension_force.to_bits())
        {
            crawl_max_force_clamp_frames = crawl_max_force_clamp_frames.saturating_add(1);
        }
        let up_y = crawl_sxs
            .chassis
            .orientation()
            .rotate_unit_vec3(owo_engine_math::UnitVec3::Y)
            .y()
            .to_bits();
        if up_y < crawl_min_up_y_bits {
            crawl_min_up_y_bits = up_y;
        }
    }
    let crawl_z_progress_bits = crawl_sxs
        .chassis
        .position()
        .z
        .to_fixed_saturating()
        .to_bits()
        .saturating_sub(start_z);

    // 3. Jump-landing off interior .wood ramp at matched approach speed (240 frames = 4.0 s).
    let mut jump_sxs = SxsState::at(
        WorldVec3::new(
            WorldCoord::from_int(12),
            WorldCoord::from_fixed(Fixed::from_bits(78_643)),
            WorldCoord::from_int(-8),
        ),
        FxQuat::IDENTITY,
    );
    let approach_vz = if rate == SubstepRate::Hz120 {
        Fixed::from_bits(13_107) // 0.20 u/substep = 0.40 u/60Hz-frame
    } else {
        Fixed::from_bits(26_214) // 0.40 u/60Hz-frame
    };
    jump_sxs
        .chassis
        .set_velocity(FxVec3::new(Fixed::ZERO, Fixed::ZERO, approach_vz));
    let jump_input = SxsInput::new(
        Fixed::ONE,
        Fixed::ZERO,
        Fixed::ZERO,
        DrivetrainMode::FourWd,
        false,
    );
    let mut jump_peak_compression_bits = 0i32;
    let mut jump_peak_height_bits = 0i32;
    let mut jump_airborne_frames = 0u32;

    for frame in 0..240u32 {
        let inp = if frame < 150 {
            jump_input
        } else {
            SxsInput::ZERO
        };
        let report = step_sxs_frame(&mut jump_sxs, &cfg, &inp, &bp, rate);
        let (sat, inv) = audit_sxs_state(&jump_sxs, &cfg);
        if sat {
            saturation_faults = saturation_faults.saturating_add(1);
        }
        if inv {
            invariant_violations = invariant_violations.saturating_add(1);
        }
        for w in jump_sxs.wheels {
            if w.compression > jump_peak_compression_bits {
                jump_peak_compression_bits = w.compression;
            }
        }
        let y_bits = jump_sxs
            .chassis
            .position()
            .y
            .to_fixed_saturating()
            .to_bits();
        if y_bits > jump_peak_height_bits {
            jump_peak_height_bits = y_bits;
        }
        if report.grounded_wheels == 0 {
            jump_airborne_frames = jump_airborne_frames.saturating_add(1);
        }
    }

    SubstepStabilityMetrics {
        rate_hz: rate.hz(),
        substeps_per_frame: rate.substeps_per_60hz_frame(),
        drop_peak_compression_bits,
        drop_bump_stop_frames,
        drop_peak_rebound_y_bits,
        drop_settle_frame,
        crawl_z_progress_bits,
        crawl_max_force_clamp_frames,
        crawl_min_up_y_bits,
        jump_peak_compression_bits,
        jump_peak_height_bits,
        jump_airborne_frames,
        invariant_violations,
        saturation_faults,
    }
}

/// POD `World` for the `PHYS-06` 1,000,000-tick autonomous extreme-input SxS parity soak.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
struct Phys06SoakWorld {
    pub header: SimHeader,
    pub sxs: SxsState,
    pub current_input: SxsInput,
    pub hold_remaining: u32,
    pub inverted_ticks: u32,
    pub saturation_faults: u32,
    pub invariant_violations: u32,
    pub drivetrain_switches: u32,
    pub self_right_count: u32,
    pub grounded_wheel_ticks: u64,
}

const _: () = assert!(core::mem::offset_of!(Phys06SoakWorld, header) == 0);

impl Phys06SoakWorld {
    /// Construct a fresh [`Phys06SoakWorld`] positioned at the center of the mixed-terrain arena.
    pub fn new(world_seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(world_seed, map_hash),
            sxs: SxsState::at(
                WorldVec3::new(
                    WorldCoord::from_int(-4),
                    WorldCoord::from_fixed(Fixed::from_bits(98_304)), // 1.5 m
                    WorldCoord::from_int(-4),
                ),
                FxQuat::IDENTITY,
            ),
            current_input: SxsInput::ZERO,
            hold_remaining: 0,
            inverted_ticks: 0,
            saturation_faults: 0,
            invariant_violations: 0,
            drivetrain_switches: 0,
            self_right_count: 0,
            grounded_wheel_ticks: 0,
        }
    }
}

/// Runtime context passed into [`Phys06SoakWorld::step`].
struct Phys06SoakStepCtx {
    bvh: StaticBvh,
    config: SxsConfig,
}

impl World for Phys06SoakWorld {
    type Input = Phys06SoakStepCtx;

    #[inline]
    fn header(&self) -> &SimHeader {
        &self.header
    }

    #[inline]
    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, ctx: &Self::Input) {
        self.header.tick_count = self.header.tick_count.wrapping_add(1);

        // Autonomous deterministic ChaCha8 fuzzer generating extreme steering/throttle/brake/drivetrain inputs.
        if self.hold_remaining == 0 {
            let w0 = self.header.rng_state.next_u32();
            let w1 = self.header.rng_state.next_u32();

            self.hold_remaining = 4 + (w0 & 31); // 4..=35 ticks per hold

            let throttle = match (w0 >> 5) & 7 {
                0..=3 => Fixed::ONE,
                4..=5 => Fixed::ONE.saturating_neg(),
                6 => Fixed::HALF,
                _ => Fixed::ZERO,
            };
            let brake = if ((w0 >> 8) & 7) == 0 {
                Fixed::ONE
            } else {
                Fixed::ZERO
            };
            let steer = match (w0 >> 11) & 3 {
                0 => Fixed::ONE.saturating_neg(),
                1 => Fixed::ONE,
                2 => Fixed::from_bits(i32::from(u16::try_from(w1 & 0xFFFF).unwrap_or(0)) - 32_768),
                _ => Fixed::ZERO,
            };
            let next_mode = match (w0 >> 13) % 3 {
                0 => DrivetrainMode::TwoWd,
                1 => DrivetrainMode::FourWd,
                _ => DrivetrainMode::DiffLock,
            };
            if next_mode.to_u8() != self.current_input.drivetrain {
                self.drivetrain_switches = self.drivetrain_switches.saturating_add(1);
            }
            let handbrake = ((w0 >> 16) & 15) == 0;

            self.current_input = SxsInput::new(throttle, brake, steer, next_mode, handbrake);
        }
        self.hold_remaining -= 1;

        let bp = DualBroadphase::static_only(&ctx.bvh);
        let report = step_sxs(&mut self.sxs, &ctx.config, &self.current_input, &bp);
        self.grounded_wheel_ticks = self
            .grounded_wheel_ticks
            .wrapping_add(u64::from(report.grounded_wheels));

        // Deterministic auto-righting after 120 inverted ticks so the 1M-tick soak keeps
        // driving on all 4 wheels across all 7 biomes instead of sliding upside-down.
        let up_y = self
            .sxs
            .chassis
            .orientation()
            .rotate_unit_vec3(owo_engine_math::UnitVec3::Y)
            .y()
            .to_bits();
        if up_y < 0 {
            self.inverted_ticks = self.inverted_ticks.saturating_add(1);
            if self.inverted_ticks >= 120 {
                let p = self.sxs.chassis.position();
                let lifted =
                    WorldVec3::new(p.x, p.y.saturating_add_fixed(Fixed::from_bits(98_304)), p.z);
                self.sxs = SxsState::at(lifted, FxQuat::IDENTITY);
                self.inverted_ticks = 0;
                self.self_right_count = self.self_right_count.saturating_add(1);
            }
        } else {
            self.inverted_ticks = 0;
        }

        let (sat, inv) = audit_sxs_state(&self.sxs, &ctx.config);
        if sat {
            self.saturation_faults = self.saturation_faults.saturating_add(1);
        }
        if inv {
            self.invariant_violations = self.invariant_violations.saturating_add(1);
        }
    }
}

/// Summary report emitted by [`run_phys06_soak`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Phys06SoakReport {
    pub rate_hz: u16,
    pub ticks_executed: u64,
    pub seed: u64,
    pub state_hash: [u8; 32],
    pub chain_hash: [u8; 32],
    pub saturation_faults: u32,
    pub invariant_violations: u32,
    pub drivetrain_switches: u32,
    pub grounded_wheel_ticks: u64,
}

/// Execute the deterministic `PHYS-06` mixed-terrain SxS parity soak for `ticks` ticks.
pub fn run_phys06_soak(
    rate: SubstepRate,
    ticks: u64,
    seed: u64,
) -> Result<Phys06SoakReport, SimError> {
    let ctx = Phys06SoakStepCtx {
        bvh: build_phys06_mixed_terrain_bvh(),
        config: sxs_config_for_rate(rate),
    };
    let mut driver = SimDriver::new(Phys06SoakWorld::new(seed, PHYS06_SOAK_MAP_HASH), ctx)?;
    for _ in 0..ticks {
        let _ = driver.tick();
    }
    let w = driver.world();
    Ok(Phys06SoakReport {
        rate_hz: rate.hz(),
        ticks_executed: driver.tick_count(),
        seed,
        state_hash: driver.state_hash(),
        chain_hash: driver.chain_hash(),
        saturation_faults: w.saturation_faults,
        invariant_violations: w.invariant_violations,
        drivetrain_switches: w.drivetrain_switches,
        grounded_wheel_ticks: w.grounded_wheel_ticks,
    })
}
