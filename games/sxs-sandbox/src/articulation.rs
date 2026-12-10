//! Read-only fixed-point visual suspension articulation derived from [`SxsWorld`].
//!
//! Computes deterministic world-space transforms for:
//! - the chassis body,
//! - front double A-arms (`FL`, `FR`),
//! - rear trailing arms (`RL`, `RR`),
//! - 4 coilover shock assemblies (oriented mount-to-hub with Y-scale compression ratio),
//! - 4 wheel assemblies (steered front hubs + accumulated spin angle).
//!
//! Strictly read-only: takes `&SxsWorld` and never mutates simulation state.

use owo_engine_math::{Angle, Fixed, FxQuat, FxVec3, UnitVec3, WorldVec3, atan2_fixed, isqrt_u64};
use owo_engine_sim::{SxsConfig, WHEEL_COUNT, WHEEL_FL, WHEEL_FR};

use crate::SxsWorld;

/// Inboard X offset of front A-arm inner chassis pivots (half-width of front frame rail).
const FRONT_ARM_INNER_X: Fixed = Fixed::from_bits(22_938); // 0.35
/// Forward Z offset of rear trailing-arm chassis pivot relative to rear wheel mount.
const REAR_TRAILING_PIVOT_Z_OFFSET: Fixed = Fixed::from_bits(58_982); // 0.90
/// Vertical offset of upper coilover shock tower above `WheelConfig::local_mount.y`.
const COILOVER_UPPER_Y_OFFSET: Fixed = Fixed::from_bits(29_491); // 0.45
/// Minimum non-zero coilover compression ratio clamp (`0.20`).
const MIN_COILOVER_RATIO: Fixed = Fixed::from_bits(13_107);
/// Maximum coilover compression ratio clamp (`1.50`).
const MAX_COILOVER_RATIO: Fixed = Fixed::from_bits(98_304);

/// Pure fixed-point world-space transform for a visual SxS sub-assembly.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartTransform {
    pub world_pos: WorldVec3,
    pub rotation: FxQuat,
    pub scale: FxVec3,
}

impl PartTransform {
    /// Append this transform's canonical little-endian bytes to a `blake3` hasher.
    fn feed_hash(&self, hasher: &mut blake3::Hasher) {
        hasher.update(&self.world_pos.x.to_bits().to_le_bytes());
        hasher.update(&self.world_pos.y.to_bits().to_le_bytes());
        hasher.update(&self.world_pos.z.to_bits().to_le_bytes());
        hasher.update(&self.rotation.x().to_bits().to_le_bytes());
        hasher.update(&self.rotation.y().to_bits().to_le_bytes());
        hasher.update(&self.rotation.z().to_bits().to_le_bytes());
        hasher.update(&self.rotation.w().to_bits().to_le_bytes());
        hasher.update(&self.scale.x.to_bits().to_le_bytes());
        hasher.update(&self.scale.y.to_bits().to_le_bytes());
        hasher.update(&self.scale.z.to_bits().to_le_bytes());
    }
}

/// Suspension linkage geometry kind for a vehicle corner.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmKind {
    /// Front double A-arm pivoting laterally in the chassis `XY` plane (`FL`, `FR`).
    FrontAArm = 0,
    /// Rear trailing arm pivoting longitudinally in the chassis `YZ` plane (`RL`, `RR`).
    RearTrailingArm = 1,
}

/// Read-only derived visual articulation for one SxS corner (`FL`, `FR`, `RL`, or `RR`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CornerArticulation {
    pub wheel_index: u8,
    pub arm_kind: ArmKind,
    /// Wheel hub position in chassis-local `I16F16` coordinates.
    pub hub_pos_local: FxVec3,
    /// Suspension arm swing angle in BAM (`u32`).
    pub arm_pivot_angle: Angle,
    /// Current coilover eye-to-eye length (`I16F16`).
    pub coilover_length: Fixed,
    /// Current coilover length divided by rest coilover length (`I16F16`), clamped to `[0.20, 1.50]`.
    pub coilover_compression_ratio: Fixed,
    pub grounded: bool,
    /// Front A-arm or rear trailing-arm transform (local `+Z` or `+X` oriented toward the hub).
    pub arm: PartTransform,
    /// Coilover shock transform (local `-Y` oriented from upper tower toward hub, Y-scaled by ratio).
    pub coilover: PartTransform,
    /// Wheel mesh transform (steered by `steer_yaw` and spun by `spin_angle`).
    pub wheel: PartTransform,
}

/// Complete read-only visual articulation readout for the SxS vehicle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SxsArticulation {
    pub chassis: PartTransform,
    pub corners: [CornerArticulation; WHEEL_COUNT],
}

impl SxsArticulation {
    /// Derive all visual suspension, coilover, and wheel transforms purely from `&SxsWorld`.
    pub fn derive(world: &SxsWorld, config: &SxsConfig) -> Self {
        let chassis_pos = world.chassis.position();
        let chassis_rot = world.chassis.orientation();
        let readout = world.visual_readout();

        let chassis = PartTransform {
            world_pos: chassis_pos,
            rotation: chassis_rot,
            scale: FxVec3::ONE,
        };

        let rest_len = config.rest_length.max(Fixed::from_bits(64));

        let corners = core::array::from_fn(|wi| {
            let wheel_cfg = config.wheels[wi];
            let wheel_vis = readout.wheels[wi];
            let mount = wheel_cfg.local_mount;
            let hub_local = FxVec3::new(
                mount.x,
                mount.y.saturating_sub(wheel_vis.hub_travel),
                mount.z,
            );
            let rest_hub_local = FxVec3::new(mount.x, mount.y.saturating_sub(rest_len), mount.z);

            let is_front = wi == WHEEL_FL || wi == WHEEL_FR;
            let (arm_kind, pivot_local, arm_axis_ref, arm_pivot_angle) = if is_front {
                let inner_x = if mount.x.to_bits() < 0 {
                    FRONT_ARM_INNER_X.saturating_neg()
                } else {
                    FRONT_ARM_INNER_X
                };
                let pivot = FxVec3::new(inner_x, mount.y, mount.z);
                let delta = hub_local.saturating_sub(pivot);
                let angle = atan2_fixed(delta.y, delta.x.saturating_abs());
                let ref_axis = if mount.x.to_bits() < 0 {
                    UnitVec3::X.neg()
                } else {
                    UnitVec3::X
                };
                (ArmKind::FrontAArm, pivot, ref_axis, angle)
            } else {
                let pivot = FxVec3::new(
                    mount.x,
                    mount.y,
                    mount.z.saturating_add(REAR_TRAILING_PIVOT_Z_OFFSET),
                );
                let delta = hub_local.saturating_sub(pivot);
                // Trailing arm extends along -Z from forward pivot to rear hub.
                let angle = atan2_fixed(delta.y, delta.z.saturating_neg());
                (ArmKind::RearTrailingArm, pivot, UnitVec3::Z.neg(), angle)
            };

            let arm_delta = hub_local.saturating_sub(pivot_local);
            let arm_len = fixed_vec3_len(arm_delta).max(Fixed::from_bits(64));
            let arm_dir_local = UnitVec3::from_fx_vec3_or(arm_delta, arm_axis_ref);
            let arm_local_rot = FxQuat::from_rotation_arc(arm_axis_ref, arm_dir_local);
            let arm_mid_local = midpoint_fx(pivot_local, hub_local);
            let arm_scale = if is_front {
                FxVec3::new(arm_len, Fixed::ONE, Fixed::ONE)
            } else {
                FxVec3::new(Fixed::ONE, Fixed::ONE, arm_len)
            };
            let arm = PartTransform {
                world_pos: chassis_pos.saturating_add_fixed(chassis_rot.rotate_vec3(arm_mid_local)),
                rotation: chassis_rot.mul(arm_local_rot),
                scale: arm_scale,
            };

            // Coilover spans from upper shock tower (above mount) to hub.
            let upper_tower_local = FxVec3::new(
                mount.x,
                mount.y.saturating_add(COILOVER_UPPER_Y_OFFSET),
                mount.z,
            );
            let coil_delta = hub_local.saturating_sub(upper_tower_local);
            let rest_coil_delta = rest_hub_local.saturating_sub(upper_tower_local);
            let coilover_length = fixed_vec3_len(coil_delta).max(Fixed::from_bits(64));
            let rest_coil_length = fixed_vec3_len(rest_coil_delta).max(Fixed::from_bits(64));
            let coilover_compression_ratio = div_fixed_clamped(
                coilover_length,
                rest_coil_length,
                MIN_COILOVER_RATIO,
                MAX_COILOVER_RATIO,
            );

            let coil_dir_local = UnitVec3::from_fx_vec3_or(coil_delta, UnitVec3::Y.neg());
            let coil_local_rot = FxQuat::from_rotation_arc(UnitVec3::Y.neg(), coil_dir_local);
            let coil_mid_local = midpoint_fx(upper_tower_local, hub_local);
            let coilover = PartTransform {
                world_pos: chassis_pos
                    .saturating_add_fixed(chassis_rot.rotate_vec3(coil_mid_local)),
                rotation: chassis_rot.mul(coil_local_rot),
                scale: FxVec3::new(Fixed::ONE, coilover_compression_ratio, Fixed::ONE),
            };

            // Wheel hub world position and steered + spinning orientation.
            let steer_q = FxQuat::from_rotation_y(wheel_vis.steer_yaw);
            let spin_q = FxQuat::from_rotation_x(wheel_vis.spin_angle);
            let wheel_rot = chassis_rot.mul(steer_q).mul(spin_q);
            let wheel = PartTransform {
                world_pos: chassis_pos.saturating_add_fixed(chassis_rot.rotate_vec3(hub_local)),
                rotation: wheel_rot,
                scale: FxVec3::ONE,
            };

            CornerArticulation {
                wheel_index: u8::try_from(wi).unwrap_or(0),
                arm_kind,
                hub_pos_local: hub_local,
                arm_pivot_angle,
                coilover_length,
                coilover_compression_ratio,
                grounded: wheel_vis.grounded != 0,
                arm,
                coilover,
                wheel,
            }
        });

        Self { chassis, corners }
    }

    /// Compute a canonical `blake3` digest over all derived fixed-point articulation transforms.
    pub fn blake3_hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"sxs-sandbox/articulation/v1");
        self.chassis.feed_hash(&mut hasher);
        for corner in &self.corners {
            hasher.update(&[
                corner.wheel_index,
                corner.arm_kind as u8,
                u8::from(corner.grounded),
            ]);
            hasher.update(&corner.arm_pivot_angle.to_bits().to_le_bytes());
            hasher.update(&corner.coilover_length.to_bits().to_le_bytes());
            hasher.update(&corner.coilover_compression_ratio.to_bits().to_le_bytes());
            corner.arm.feed_hash(&mut hasher);
            corner.coilover.feed_hash(&mut hasher);
            corner.wheel.feed_hash(&mut hasher);
        }
        *hasher.finalize().as_bytes()
    }
}

#[inline]
const fn midpoint_fx(a: FxVec3, b: FxVec3) -> FxVec3 {
    let mx = ((a.x.to_bits() as i64) + (b.x.to_bits() as i64)) >> 1;
    let my = ((a.y.to_bits() as i64) + (b.y.to_bits() as i64)) >> 1;
    let mz = ((a.z.to_bits() as i64) + (b.z.to_bits() as i64)) >> 1;
    FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32(mx)),
        Fixed::from_bits(saturate_i64_to_i32(my)),
        Fixed::from_bits(saturate_i64_to_i32(mz)),
    )
}

#[inline]
const fn fixed_vec3_len(v: FxVec3) -> Fixed {
    let x = v.x.to_bits().unsigned_abs() as u64;
    let y = v.y.to_bits().unsigned_abs() as u64;
    let z = v.z.to_bits().unsigned_abs() as u64;
    let sq = x
        .saturating_mul(x)
        .saturating_add(y.saturating_mul(y))
        .saturating_add(z.saturating_mul(z));
    let root = isqrt_u64(sq);
    let max_i32 = i32::MAX.cast_unsigned();
    let clamped = if root > max_i32 { max_i32 } else { root };
    Fixed::from_bits(clamped.cast_signed())
}

#[inline]
const fn div_fixed_clamped(num: Fixed, den: Fixed, min: Fixed, max: Fixed) -> Fixed {
    let d = den.to_bits() as i64;
    if d <= 0 {
        return max;
    }
    let q = ((num.to_bits() as i64) << Fixed::FRAC_BITS) / d;
    let lo = min.to_bits() as i64;
    let hi = max.to_bits() as i64;
    let clamped = if q < lo {
        lo
    } else if q > hi {
        hi
    } else {
        q
    };
    Fixed::from_bits(saturate_i64_to_i32(clamped))
}

#[inline]
const fn saturate_i64_to_i32(v: i64) -> i32 {
    let clamped = if v < i32::MIN as i64 {
        i32::MIN as i64
    } else if v > i32::MAX as i64 {
        i32::MAX as i64
    } else {
        v
    };
    let b = clamped.to_le_bytes();
    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
