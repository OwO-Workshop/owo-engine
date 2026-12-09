//! Deterministic single-rigid-body chassis dynamics & hull rollover depenetration (`PHYS-04`).
//!
//! Uses `I48F16` (`WorldVec3`) world position, `I16F16` (`FxVec3`) linear/angular velocity,
//! `I2F30` (`FxQuat`) unit orientation quaternion, and constant diagonal local inverse inertia
//! (zero dynamic 3×3 matrix inversions).
//!
//! Zero floats, zero `i128`, zero `HashMap`/`HashSet`, zero per-tick heap allocations;
//! bit-identical across native and `wasm32-unknown-unknown`.

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{
    Angle, Fixed, FxQuat, FxVec3, UnitFixed, UnitVec3, WorldCoord, WorldVec3, isqrt_u64,
};

use crate::{ColliderId, DualBroadphase, Sphere, SurfaceTag, surface_traction};

/// Maximum number of local collision spheres in a [`ChassisHull`].
pub const MAX_HULL_SPHERES: usize = 8;

const MAX_HULL_SPHERES_U8: u8 = 8;
const _: () = assert!(MAX_HULL_SPHERES_U8 as usize == MAX_HULL_SPHERES);

/// Hard upper bound on hull depenetration & impulse solver iterations per tick.
pub const MAX_DEPENETRATION_ITERS: u8 = 8;

/// Conversion multiplier from `I16F16` radians to `u32` BAM (`round(2^32 / (2 * pi))`).
const RAD_TO_BAM_SCALE: u64 = 683_565_276;

const FLAG_IN_CONTACT: u32 = 1 << 0;
const FLAG_DEPENETRATED: u32 = 1 << 1;
const FLAG_INVERTED: u32 = 1 << 2;
const FLAG_AT_REST: u32 = 1 << 3;

/// Single local-space collision sphere attached to a [`ChassisHull`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct HullSphere {
    /// Center offset from chassis center of mass in body-local `I16F16` coordinates.
    pub local_offset: FxVec3,
    /// Non-negative sphere radius (`I16F16`).
    pub radius: Fixed,
}

impl HullSphere {
    /// Construct a [`HullSphere`], clamping negative radii to `Fixed::ZERO`.
    #[inline]
    pub const fn new(local_offset: FxVec3, radius: Fixed) -> Self {
        Self {
            local_offset,
            radius: radius.max(Fixed::ZERO),
        }
    }
}

/// Fixed-capacity compound-sphere collision hull for chassis underbody and roof rollover.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ChassisHull {
    spheres: [HullSphere; MAX_HULL_SPHERES],
    count: u8,
}

impl Default for ChassisHull {
    fn default() -> Self {
        // Default 2.0 × 1.4 × 3.5 m chassis with 0.30 m corner spheres (4 underbody + 4 roof).
        Self::box_corners(
            FxVec3::new(
                Fixed::ONE,
                Fixed::from_bits(45_875),
                Fixed::from_bits(114_688),
            ),
            Fixed::from_bits(19_661),
        )
    }
}

impl ChassisHull {
    /// Construct a [`ChassisHull`] from up to [`MAX_HULL_SPHERES`] local spheres.
    pub fn new(spheres: &[HullSphere]) -> Self {
        let mut arr = [HullSphere::new(FxVec3::ZERO, Fixed::ZERO); MAX_HULL_SPHERES];
        let n = spheres.len().min(MAX_HULL_SPHERES);
        let mut i = 0;
        while i < n {
            arr[i] = HullSphere::new(spheres[i].local_offset, spheres[i].radius);
            i += 1;
        }
        Self {
            spheres: arr,
            count: u8::try_from(n).unwrap_or(MAX_HULL_SPHERES_U8),
        }
    }

    /// Construct an 8-sphere box/roll-cage hull (4 underbody corners + 4 roof corners)
    /// inset by `corner_radius` so outer surfaces sit at `±half_extents`.
    pub const fn box_corners(half_extents: FxVec3, corner_radius: Fixed) -> Self {
        let r = corner_radius.max(Fixed::from_bits(64));
        let hx = half_extents
            .x
            .saturating_abs()
            .saturating_sub(r)
            .max(Fixed::ZERO);
        let hy = half_extents
            .y
            .saturating_abs()
            .saturating_sub(r)
            .max(Fixed::ZERO);
        let hz = half_extents
            .z
            .saturating_abs()
            .saturating_sub(r)
            .max(Fixed::ZERO);
        let nx = hx.saturating_neg();
        let ny = hy.saturating_neg();
        let nz = hz.saturating_neg();

        Self {
            spheres: [
                // 4 underbody corners
                HullSphere::new(FxVec3::new(nx, ny, nz), r),
                HullSphere::new(FxVec3::new(hx, ny, nz), r),
                HullSphere::new(FxVec3::new(nx, ny, hz), r),
                HullSphere::new(FxVec3::new(hx, ny, hz), r),
                // 4 roof / roll-cage corners (for rollover & inverted depenetration)
                HullSphere::new(FxVec3::new(nx, hy, nz), r),
                HullSphere::new(FxVec3::new(hx, hy, nz), r),
                HullSphere::new(FxVec3::new(nx, hy, hz), r),
                HullSphere::new(FxVec3::new(hx, hy, hz), r),
            ],
            count: 8,
        }
    }

    /// Active hull spheres.
    #[inline]
    pub fn spheres(&self) -> &[HullSphere] {
        &self.spheres[..usize::from(self.count)]
    }

    /// Number of active hull spheres.
    #[inline]
    pub const fn len(&self) -> usize {
        self.count as usize
    }

    /// Returns `true` iff no hull spheres are configured.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }
}

/// Deterministic tuning parameters for single-rigid-body chassis dynamics (zero floats).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ChassisConfig {
    /// Inverse mass (`1 / m` in `I16F16`; `0` = immovable body).
    pub inv_mass: Fixed,
    /// Constant diagonal local-space inverse inertia `(inv_ix, inv_iy, inv_iz)` (`>= 0`).
    ///
    /// Eliminates dynamic 3×3 matrix inversions: `I_world^-1 * v = q * (inv_I * (q^* * v))`.
    pub inv_inertia_local: FxVec3,
    /// Downward gravitational acceleration (local units per tick²).
    pub gravity: Fixed,
    /// Per-tick linear velocity damping fraction in `[0, 1]` (`I2F30`).
    pub linear_damping: UnitFixed,
    /// Per-tick angular velocity damping fraction in `[0, 1]` (`I2F30`).
    pub angular_damping: UnitFixed,
    /// Hard upper bound on per-tick gyroscopic angular-velocity delta (`I16F16` rad/tick).
    pub max_gyro_accel: Fixed,
    /// Maximum linear velocity magnitude (`I16F16` units/tick).
    pub max_linear_speed: Fixed,
    /// Maximum angular velocity magnitude (`I16F16` rad/tick).
    pub max_angular_speed: Fixed,
    /// Coefficient of restitution in `[0, 1]` (`I2F30`).
    pub restitution: UnitFixed,
    /// Normal approach speed below which restitution is suppressed to `0` (anti-jitter).
    pub restitution_velocity_threshold: Fixed,
    /// Base Coulomb friction coefficient (`I16F16`, scaled by surface dot-tag traction).
    pub friction: Fixed,
    /// Surface standoff margin (`I16F16`) to prevent rounding re-penetration.
    pub skin_width: Fixed,
    /// Hard cap on positional depenetration magnitude per solver iteration (`I16F16`).
    pub max_depenetration_per_iter: Fixed,
    /// Maximum depenetration & impulse solver iterations per tick (`1..=MAX_DEPENETRATION_ITERS`).
    pub max_depenetration_iters: u8,
    /// Linear speed threshold below which a supported chassis snaps to rest (`I16F16`).
    pub linear_sleep_speed: Fixed,
    /// Angular speed threshold below which a supported chassis snaps to rest (`I16F16`).
    pub angular_sleep_speed: Fixed,
    /// Compound-sphere chassis collision hull.
    pub hull: ChassisHull,
}

impl Default for ChassisConfig {
    fn default() -> Self {
        let half_extents = FxVec3::new(
            Fixed::ONE,
            Fixed::from_bits(45_875),
            Fixed::from_bits(114_688),
        );
        let inv_mass = Fixed::ONE;
        Self {
            inv_mass,
            inv_inertia_local: Self::box_inv_inertia(inv_mass, half_extents),
            gravity: Fixed::from_bits(524), // ~0.008 u/tick²
            linear_damping: UnitFixed::saturating_from_ratio(5, 1_000),
            angular_damping: UnitFixed::saturating_from_ratio(15, 1_000),
            max_gyro_accel: Fixed::from_bits(4_096), // 0.0625 rad/tick
            max_linear_speed: Fixed::from_int(2),
            max_angular_speed: Fixed::HALF,
            restitution: UnitFixed::saturating_from_ratio(1, 5),
            restitution_velocity_threshold: Fixed::from_bits(1_024),
            friction: Fixed::from_bits(39_322), // ~0.60
            skin_width: Fixed::from_bits(256),  // 1/256
            max_depenetration_per_iter: Fixed::HALF,
            max_depenetration_iters: 4,
            linear_sleep_speed: Fixed::from_bits(64),
            angular_sleep_speed: Fixed::from_bits(64),
            hull: ChassisHull::box_corners(half_extents, Fixed::from_bits(19_661)),
        }
    }
}

impl ChassisConfig {
    /// Compute constant diagonal local inverse inertia `(inv_ix, inv_iy, inv_iz)` for a solid box
    /// with inverse mass `inv_mass` and `half_extents = (hx, hy, hz)`:
    ///
    /// `I_x = (1/3) m (hy² + hz²) => inv_I_x = 3 * inv_mass / (hy² + hz²)`.
    pub const fn box_inv_inertia(inv_mass: Fixed, half_extents: FxVec3) -> FxVec3 {
        let im = inv_mass.max(Fixed::ZERO);
        if im.to_bits() == 0 {
            return FxVec3::ZERO;
        }
        let hx = half_extents.x.saturating_abs();
        let hy = half_extents.y.saturating_abs();
        let hz = half_extents.z.saturating_abs();

        let hx2 = ((hx.to_bits() as i64) * (hx.to_bits() as i64)) >> Fixed::FRAC_BITS;
        let hy2 = ((hy.to_bits() as i64) * (hy.to_bits() as i64)) >> Fixed::FRAC_BITS;
        let hz2 = ((hz.to_bits() as i64) * (hz.to_bits() as i64)) >> Fixed::FRAC_BITS;

        let num = (im.to_bits() as i64) * 3;
        let inv_ix = div_q16_positive(num, hy2 + hz2);
        let inv_iy = div_q16_positive(num, hx2 + hz2);
        let inv_iz = div_q16_positive(num, hx2 + hy2);
        FxVec3::new(inv_ix, inv_iy, inv_iz)
    }

    #[inline]
    const fn effective_inv_mass(&self) -> Fixed {
        self.inv_mass.max(Fixed::ZERO)
    }

    #[inline]
    const fn effective_inv_inertia(&self) -> FxVec3 {
        FxVec3::new(
            self.inv_inertia_local.x.max(Fixed::ZERO),
            self.inv_inertia_local.y.max(Fixed::ZERO),
            self.inv_inertia_local.z.max(Fixed::ZERO),
        )
    }

    #[inline]
    const fn effective_max_iters(&self) -> u8 {
        if self.max_depenetration_iters == 0 {
            1
        } else if self.max_depenetration_iters > MAX_DEPENETRATION_ITERS {
            MAX_DEPENETRATION_ITERS
        } else {
            self.max_depenetration_iters
        }
    }
}

/// External per-tick force and torque accumulator applied to a chassis (e.g. from `PHYS-05` wheels).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ChassisWrench {
    /// Net world-space linear force per tick (`I16F16`).
    pub force: FxVec3,
    /// Net world-space torque per tick (`I16F16`).
    pub torque: FxVec3,
}

impl ChassisWrench {
    pub const ZERO: Self = Self {
        force: FxVec3::ZERO,
        torque: FxVec3::ZERO,
    };

    #[inline]
    pub const fn new(force: FxVec3, torque: FxVec3) -> Self {
        Self { force, torque }
    }

    /// Accumulate a world-space force acting through the center of mass.
    #[inline]
    pub fn add_force(&mut self, force: FxVec3) {
        self.force = self.force.saturating_add(force);
    }

    /// Accumulate a pure world-space torque.
    #[inline]
    pub fn add_torque(&mut self, torque: FxVec3) {
        self.torque = self.torque.saturating_add(torque);
    }

    /// Accumulate a world-space `force` applied at `world_offset` from the center of mass.
    #[inline]
    pub fn add_force_at_offset(&mut self, force: FxVec3, world_offset: FxVec3) {
        self.force = self.force.saturating_add(force);
        self.torque = self.torque.saturating_add(world_offset.cross(force));
    }
}

/// 72-byte zero-padding POD single-rigid-body chassis state directly embeddable inside `World`.
///
/// Stores `I48F16` world position, `I16F16` linear/angular velocity, and `I2F30` unit quaternion.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Pod, Zeroable)]
pub struct ChassisState {
    pub pos_x: i64,
    pub pos_y: i64,
    pub pos_z: i64,
    pub vel_x: i32,
    pub vel_y: i32,
    pub vel_z: i32,
    pub ang_vel_x: i32,
    pub ang_vel_y: i32,
    pub ang_vel_z: i32,
    pub rot_x: i32,
    pub rot_y: i32,
    pub rot_z: i32,
    pub rot_w: i32,
    pub flags: u32,
    pub contact_count: u8,
    pub depenetration_iters: u8,
    pub _pad: [u8; 2],
}

const _: () = assert!(core::mem::size_of::<ChassisState>() == 72);

impl Default for ChassisState {
    fn default() -> Self {
        Self::at(WorldVec3::ZERO, FxQuat::IDENTITY)
    }
}

impl ChassisState {
    /// Construct a fresh [`ChassisState`] at `position` (`I48F16`) and `orientation` (`I2F30`).
    #[inline]
    pub const fn at(position: WorldVec3, orientation: FxQuat) -> Self {
        let q = orientation.normalized();
        let inverted = is_orientation_inverted(q);
        Self {
            pos_x: position.x.to_bits(),
            pos_y: position.y.to_bits(),
            pos_z: position.z.to_bits(),
            vel_x: 0,
            vel_y: 0,
            vel_z: 0,
            ang_vel_x: 0,
            ang_vel_y: 0,
            ang_vel_z: 0,
            rot_x: q.x().to_bits(),
            rot_y: q.y().to_bits(),
            rot_z: q.z().to_bits(),
            rot_w: q.w().to_bits(),
            flags: if inverted { FLAG_INVERTED } else { 0 },
            contact_count: 0,
            depenetration_iters: 0,
            _pad: [0; 2],
        }
    }

    /// World-space center-of-mass position (`I48F16`).
    #[inline]
    pub const fn position(&self) -> WorldVec3 {
        WorldVec3::new(
            WorldCoord::from_bits(self.pos_x),
            WorldCoord::from_bits(self.pos_y),
            WorldCoord::from_bits(self.pos_z),
        )
    }

    /// Set world-space center-of-mass position (`I48F16`).
    #[inline]
    pub fn set_position(&mut self, pos: WorldVec3) {
        self.pos_x = pos.x.to_bits();
        self.pos_y = pos.y.to_bits();
        self.pos_z = pos.z.to_bits();
    }

    /// World-space linear velocity (`I16F16`, units/tick).
    #[inline]
    pub const fn velocity(&self) -> FxVec3 {
        FxVec3::new(
            Fixed::from_bits(self.vel_x),
            Fixed::from_bits(self.vel_y),
            Fixed::from_bits(self.vel_z),
        )
    }

    /// Set world-space linear velocity (`I16F16`, units/tick).
    #[inline]
    pub fn set_velocity(&mut self, vel: FxVec3) {
        self.vel_x = vel.x.to_bits();
        self.vel_y = vel.y.to_bits();
        self.vel_z = vel.z.to_bits();
    }

    /// World-space angular velocity (`I16F16`, rad/tick).
    #[inline]
    pub const fn angular_velocity(&self) -> FxVec3 {
        FxVec3::new(
            Fixed::from_bits(self.ang_vel_x),
            Fixed::from_bits(self.ang_vel_y),
            Fixed::from_bits(self.ang_vel_z),
        )
    }

    /// Set world-space angular velocity (`I16F16`, rad/tick).
    #[inline]
    pub fn set_angular_velocity(&mut self, omega: FxVec3) {
        self.ang_vel_x = omega.x.to_bits();
        self.ang_vel_y = omega.y.to_bits();
        self.ang_vel_z = omega.z.to_bits();
    }

    /// Unit orientation quaternion (`I2F30`), normalized even if constructed via `Zeroable::zeroed()`.
    #[inline]
    pub const fn orientation(&self) -> FxQuat {
        FxQuat::from_xyzw_normalized(
            UnitFixed::from_bits(self.rot_x),
            UnitFixed::from_bits(self.rot_y),
            UnitFixed::from_bits(self.rot_z),
            UnitFixed::from_bits(self.rot_w),
        )
    }

    /// Set orientation quaternion (`I2F30`, renormalized) and refresh `FLAG_INVERTED`.
    #[inline]
    pub fn set_orientation(&mut self, rot: FxQuat) {
        let q = rot.normalized();
        self.rot_x = q.x().to_bits();
        self.rot_y = q.y().to_bits();
        self.rot_z = q.z().to_bits();
        self.rot_w = q.w().to_bits();
        if is_orientation_inverted(q) {
            self.flags |= FLAG_INVERTED;
        } else {
            self.flags &= !FLAG_INVERTED;
        }
    }

    /// Returns `true` iff any hull sphere contacted static geometry on the most recent tick.
    #[inline]
    pub const fn in_contact(&self) -> bool {
        (self.flags & FLAG_IN_CONTACT) != 0
    }

    /// Returns `true` iff positional depenetration ran on the most recent tick.
    #[inline]
    pub const fn depenetrated(&self) -> bool {
        (self.flags & FLAG_DEPENETRATED) != 0
    }

    /// Returns `true` iff the chassis local `+Y` up axis points downward (`world_up.y < 0`).
    #[inline]
    pub const fn is_inverted(&self) -> bool {
        (self.flags & FLAG_INVERTED) != 0
    }

    /// Returns `true` iff the chassis settled to rest in contact on the most recent tick.
    #[inline]
    pub const fn is_at_rest(&self) -> bool {
        (self.flags & FLAG_AT_REST) != 0
    }

    /// Number of hull sphere contacts resolved on the most recent tick.
    #[inline]
    pub const fn contact_count(&self) -> u8 {
        self.contact_count
    }

    /// Number of depenetration solver iterations executed on the most recent tick.
    #[inline]
    pub const fn depenetration_iters(&self) -> u8 {
        self.depenetration_iters
    }

    /// Apply a world-space linear impulse directly to the center of mass.
    #[inline]
    pub fn apply_impulse(&mut self, config: &ChassisConfig, impulse: FxVec3) {
        let im = config.effective_inv_mass();
        if im.to_bits() == 0 {
            return;
        }
        let vel = self
            .velocity()
            .saturating_add(impulse.saturating_mul_scalar(im));
        self.set_velocity(clamp_vec_length(
            vel,
            config.max_linear_speed.max(Fixed::ZERO),
        ));
    }

    /// Apply a world-space impulse at `world_offset` from the center of mass.
    #[inline]
    pub fn apply_impulse_at_offset(
        &mut self,
        config: &ChassisConfig,
        impulse: FxVec3,
        world_offset: FxVec3,
    ) {
        self.apply_impulse(config, impulse);
        let torque_impulse = world_offset.cross(impulse);
        let d_omega = apply_world_inv_inertia(
            self.orientation(),
            config.effective_inv_inertia(),
            torque_impulse,
        );
        let omega = self.angular_velocity().saturating_add(d_omega);
        self.set_angular_velocity(clamp_vec_length(
            omega,
            config.max_angular_speed.max(Fixed::ZERO),
        ));
    }

    /// Multiply a world-space vector by `I_world^-1` using constant diagonal local inverse inertia.
    #[inline]
    pub const fn world_inv_inertia_mul(&self, config: &ChassisConfig, v_world: FxVec3) -> FxVec3 {
        apply_world_inv_inertia(self.orientation(), config.effective_inv_inertia(), v_world)
    }

    /// Deterministic integer kinetic energy proxy (`u64`, scaled `m*|v|² + w_local^T I w_local`).
    ///
    /// Monotonically tracks true mechanical kinetic energy (`2 * E_k`) with zero floats or `i128`.
    pub const fn kinetic_energy_scaled(&self, config: &ChassisConfig) -> u64 {
        let im = config.effective_inv_mass();
        let lin_e = if im.to_bits() > 0 {
            let v_sq = self.velocity().length_sq_raw() >> 16; // Q16 squared length
            let mass_q16 = ((Fixed::SCALE as u64) << 16) / (im.to_bits().cast_unsigned() as u64);
            (v_sq >> 4).saturating_mul(mass_q16 >> 4)
        } else {
            0
        };
        let rot = self.orientation();
        let omega_local = rot.conjugate().rotate_vec3(self.angular_velocity());
        let rot_e = rotational_energy_scaled(omega_local, config.effective_inv_inertia());
        lin_e.saturating_add(rot_e)
    }
}

/// Diagnostic summary returned by [`step_chassis`] / [`step_chassis_with_origin`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChassisStepReport {
    pub contact_count: u8,
    pub depenetration_iters: u8,
    pub depenetrated: bool,
    pub is_inverted: bool,
    pub at_rest: bool,
    pub max_penetration: Fixed,
    pub total_depenetration: Fixed,
    pub gyro_delta_mag: Fixed,
    pub primary_collider: Option<ColliderId>,
}

#[derive(Clone, Copy)]
struct HullContact {
    lever_arm: FxVec3,
    normal: UnitVec3,
    penetration: Fixed,
    surface: SurfaceTag,
}

/// Apply world-space inverse inertia `I_world^-1 * v_world = q * (inv_I_local * (q^* * v_world))`
/// using constant diagonal local inverse inertia (zero dynamic 3×3 matrix inversions).
#[inline]
pub const fn apply_world_inv_inertia(
    rot: FxQuat,
    inv_inertia_local: FxVec3,
    v_world: FxVec3,
) -> FxVec3 {
    let inv_i = FxVec3::new(
        inv_inertia_local.x.max(Fixed::ZERO),
        inv_inertia_local.y.max(Fixed::ZERO),
        inv_inertia_local.z.max(Fixed::ZERO),
    );
    let local = rot.conjugate().rotate_vec3(v_world);
    let scaled = FxVec3::new(
        local.x.saturating_mul(inv_i.x),
        local.y.saturating_mul(inv_i.y),
        local.z.saturating_mul(inv_i.z),
    );
    rot.rotate_vec3(scaled)
}

/// Compute bounded world-space gyroscopic angular-velocity delta `I_world^-1 * (-(w × I w))`.
///
/// Uses constant diagonal local inverse inertia (`inv_inertia_local`) and clamps the resulting
/// delta magnitude to `max_gyro_accel` so explicit integration never explodes.
pub const fn compute_gyroscopic_delta(
    rot: FxQuat,
    ang_vel: FxVec3,
    inv_inertia_local: FxVec3,
    max_gyro_accel: Fixed,
) -> FxVec3 {
    let cap = max_gyro_accel.max(Fixed::ZERO);
    if cap.to_bits() == 0 {
        return FxVec3::ZERO;
    }
    let ix = inv_inertia_local.x.to_bits() as i64;
    let iy = inv_inertia_local.y.to_bits() as i64;
    let iz = inv_inertia_local.z.to_bits() as i64;
    if ix <= 0 || iy <= 0 || iz <= 0 {
        return FxVec3::ZERO;
    }
    if ix == iy && iy == iz {
        return FxVec3::ZERO;
    }

    let w_local = rot.conjugate().rotate_vec3(ang_vel);
    let delta_local = compute_gyro_delta_local(w_local, ix, iy, iz, cap);
    if delta_local.x.to_bits() == 0 && delta_local.y.to_bits() == 0 && delta_local.z.to_bits() == 0
    {
        return FxVec3::ZERO;
    }
    rot.rotate_vec3(delta_local)
}

/// Integrate a unit `I2F30` orientation quaternion by world-space angular velocity `ang_vel`
/// (rad/tick) using the exact exponential map and full `I2F30` re-normalization.
pub const fn integrate_orientation(rot: FxQuat, ang_vel: FxVec3) -> FxQuat {
    let q = rot.normalized();
    let speed = ang_vel.length();
    if speed.to_bits() <= 0 {
        return q;
    }
    let Some(axis) = ang_vel.try_normalize() else {
        return q;
    };
    let speed_u64 = speed.to_bits().cast_unsigned() as u64;
    let bam_u64 = (speed_u64 * RAD_TO_BAM_SCALE) >> Fixed::FRAC_BITS;
    let angle = Angle::from_bits(truncate_u64_to_u32(bam_u64));
    let dq = FxQuat::from_axis_angle(axis, angle);
    dq.mul(q).normalized()
}

/// Advance `state` by one deterministic tick against `broadphase` with `bvh_origin = WorldVec3::ZERO`.
pub fn step_chassis(
    state: &mut ChassisState,
    config: &ChassisConfig,
    wrench: &ChassisWrench,
    broadphase: &DualBroadphase<'_>,
) -> ChassisStepReport {
    step_chassis_with_origin(state, config, wrench, broadphase, WorldVec3::ZERO)
}

/// Advance `state` by one deterministic tick, rebasing `I48F16` position relative to `bvh_origin`
/// before querying `PHYS-02` `StaticBvh` / `DualBroadphase`.
pub fn step_chassis_with_origin(
    state: &mut ChassisState,
    config: &ChassisConfig,
    wrench: &ChassisWrench,
    broadphase: &DualBroadphase<'_>,
    bvh_origin: WorldVec3,
) -> ChassisStepReport {
    let inv_mass = config.effective_inv_mass();
    let inv_inertia = config.effective_inv_inertia();
    let max_lin = config.max_linear_speed.max(Fixed::ZERO);
    let max_ang = config.max_angular_speed.max(Fixed::ZERO);

    let prev_pos = state.position();
    let prev_rot = state.orientation();
    let mut vel = state.velocity();
    let mut ang_vel = state.angular_velocity();

    // 1. Apply gravity, external wrench, bounded energy-stable gyroscopic torque, and damping.
    if inv_mass.to_bits() > 0 {
        vel.y = vel.y.saturating_sub(config.gravity);
        vel = vel.saturating_add(wrench.force.saturating_mul_scalar(inv_mass));
    }

    if inv_inertia.x.to_bits() > 0 || inv_inertia.y.to_bits() > 0 || inv_inertia.z.to_bits() > 0 {
        let torque_dw = apply_world_inv_inertia(prev_rot, inv_inertia, wrench.torque);
        ang_vel = ang_vel.saturating_add(torque_dw);
    }

    let (next_ang_vel, gyro_delta_mag) =
        apply_energy_bounded_gyro(prev_rot, ang_vel, inv_inertia, config.max_gyro_accel);
    ang_vel = next_ang_vel;

    vel = damp_vec3(vel, config.linear_damping);
    ang_vel = damp_vec3(ang_vel, config.angular_damping);

    vel = clamp_vec_length(vel, max_lin);
    ang_vel = clamp_vec_length(ang_vel, max_ang);

    // 2. Semi-implicit Euler pose prediction (I48F16 position + I2F30 exponential-map quaternion).
    let mut pos = prev_pos.saturating_add_fixed(vel);
    let rot = integrate_orientation(prev_rot, ang_vel);

    // 3. Hull rollover depenetration & impulse response against StaticBvh / DualBroadphase.
    let mut total_contacts = 0u8;
    let mut solver_iters = 0u8;
    let mut depenetrated = false;
    let mut max_penetration = Fixed::ZERO;
    let mut total_depenetration = Fixed::ZERO;
    let mut primary_collider: Option<ColliderId> = None;

    let spheres = config.hull.spheres();
    let max_iters = config.effective_max_iters();
    let max_depen_step = config.max_depenetration_per_iter.max(Fixed::ZERO);
    let skin = config.skin_width.max(Fixed::ZERO);

    if !spheres.is_empty()
        && let (Some(prev_local_pos), Some(mut local_pos)) = (
            prev_pos.checked_rebase_to_fixed(bvh_origin),
            pos.checked_rebase_to_fixed(bvh_origin),
        )
    {
        let mut iter = 0u8;
        while iter < max_iters {
            let mut contacts = [HullContact {
                lever_arm: FxVec3::ZERO,
                normal: UnitVec3::Y,
                penetration: Fixed::ZERO,
                surface: SurfaceTag::Ground,
            }; MAX_HULL_SPHERES];
            let mut contact_len = 0usize;

            for sphere in spheres {
                let r_curr = rot.rotate_vec3(sphere.local_offset);
                let c_curr = local_pos.saturating_add(r_curr);

                let hit_opt = if iter == 0 {
                    let r_prev = prev_rot.rotate_vec3(sphere.local_offset);
                    let c_prev = prev_local_pos.saturating_add(r_prev);
                    let delta = c_curr.saturating_sub(c_prev);
                    broadphase
                        .sweep(Sphere::new(c_prev, sphere.radius), delta)
                        .map(|hit| {
                            let pen = if hit.penetration > Fixed::ZERO {
                                let into = dot_fx_unit(delta, hit.normal)
                                    .saturating_neg()
                                    .max(Fixed::ZERO);
                                hit.penetration.saturating_add(into)
                            } else {
                                let rem_frac = UnitFixed::ONE.saturating_sub(hit.toi);
                                let into = dot_fx_unit(delta, hit.normal)
                                    .saturating_neg()
                                    .max(Fixed::ZERO);
                                rem_frac.saturating_mul_fixed(into)
                            };
                            (hit, pen)
                        })
                } else {
                    broadphase
                        .sweep(Sphere::new(c_curr, sphere.radius), FxVec3::ZERO)
                        .map(|hit| (hit, hit.penetration))
                };

                if let Some((hit, pen)) = hit_opt {
                    if primary_collider.is_none() {
                        primary_collider = Some(hit.collider);
                    }
                    if pen > max_penetration {
                        max_penetration = pen;
                    }
                    if contact_len < MAX_HULL_SPHERES {
                        contacts[contact_len] = HullContact {
                            lever_arm: r_curr,
                            normal: hit.normal,
                            penetration: pen,
                            surface: hit.surface,
                        };
                        contact_len += 1;
                    }
                }
            }

            if contact_len == 0 {
                break;
            }

            solver_iters = solver_iters.saturating_add(1);
            let iter_contacts = u8::try_from(contact_len).unwrap_or(MAX_HULL_SPHERES_U8);
            if iter_contacts > total_contacts {
                total_contacts = iter_contacts;
            }

            // 3a. Sequential contact impulses (normal restitution + Coulomb friction).
            if inv_mass.to_bits() > 0 {
                for contact in &contacts[..contact_len] {
                    resolve_contact_impulse(
                        contact,
                        rot,
                        inv_mass,
                        inv_inertia,
                        config,
                        &mut vel,
                        &mut ang_vel,
                    );
                }
            }

            // 3b. Order-independent, bounded positional depenetration (zero velocity/energy kick).
            let push =
                compute_bounded_depenetration(&contacts[..contact_len], skin, max_depen_step);
            let push_len = push.length();
            if push_len > Fixed::ZERO {
                local_pos = local_pos.saturating_add(push);
                pos = pos.saturating_add_fixed(push);
                depenetrated = true;
                total_depenetration = total_depenetration.saturating_add(push_len);
            } else {
                break;
            }

            iter = iter.saturating_add(1);
        }
    }

    // 4. Final speed clamps & rest stabilization.
    vel = clamp_vec_length(vel, max_lin);
    ang_vel = clamp_vec_length(ang_vel, max_ang);

    let at_rest = total_contacts > 0
        && vel.length() <= config.linear_sleep_speed.max(Fixed::ZERO)
        && ang_vel.length() <= config.angular_sleep_speed.max(Fixed::ZERO);
    if at_rest {
        vel = FxVec3::ZERO;
        ang_vel = FxVec3::ZERO;
    }

    let is_inverted = is_orientation_inverted(rot);

    state.set_position(pos);
    state.set_velocity(vel);
    state.set_angular_velocity(ang_vel);
    state.set_orientation(rot);
    state.contact_count = total_contacts;
    state.depenetration_iters = solver_iters;
    state.flags = 0;
    if total_contacts > 0 {
        state.flags |= FLAG_IN_CONTACT;
    }
    if depenetrated {
        state.flags |= FLAG_DEPENETRATED;
    }
    if is_inverted {
        state.flags |= FLAG_INVERTED;
    }
    if at_rest {
        state.flags |= FLAG_AT_REST;
    }

    ChassisStepReport {
        contact_count: total_contacts,
        depenetration_iters: solver_iters,
        depenetrated,
        is_inverted,
        at_rest,
        max_penetration,
        total_depenetration,
        gyro_delta_mag,
        primary_collider,
    }
}

/// Apply normal restitution + Coulomb friction impulse for a single hull contact.
fn resolve_contact_impulse(
    contact: &HullContact,
    rot: FxQuat,
    inv_mass: Fixed,
    inv_inertia: FxVec3,
    config: &ChassisConfig,
    vel: &mut FxVec3,
    ang_vel: &mut FxVec3,
) {
    let r = contact.lever_arm;
    let n = contact.normal;

    // Point velocity at contact: v_p = vel + ang_vel × r.
    let v_p = vel.saturating_add(ang_vel.cross(r));
    let vn = dot_fx_unit(v_p, n);
    if vn.to_bits() >= 0 {
        return;
    }

    let k_n = effective_inv_mass_along_dir(r, n, rot, inv_mass, inv_inertia);
    if k_n <= 0 {
        return;
    }

    let approach_speed = vn.saturating_neg();
    let e_bits = if approach_speed <= config.restitution_velocity_threshold.max(Fixed::ZERO) {
        0i64
    } else {
        config
            .restitution
            .clamp(UnitFixed::ZERO, UnitFixed::ONE)
            .to_bits() as i64
    };
    let one_plus_e_q30 = (UnitFixed::SCALE as i64) + e_bits;
    let num_q16 = ((approach_speed.to_bits() as i64) * one_plus_e_q30) >> UnitFixed::FRAC_BITS;
    let jn_bits = (num_q16 << Fixed::FRAC_BITS) / k_n;
    if jn_bits <= 0 {
        return;
    }
    let jn = Fixed::from_bits(saturate_i64_to_i32(jn_bits));
    let jn_vec = n.scale(jn);

    *vel = vel.saturating_add(jn_vec.saturating_mul_scalar(inv_mass));
    let d_omega_n = apply_world_inv_inertia(rot, inv_inertia, r.cross(jn_vec));
    *ang_vel = ang_vel.saturating_add(d_omega_n);

    // Coulomb friction impulse along tangential relative velocity.
    let mu = config
        .friction
        .max(Fixed::ZERO)
        .saturating_mul(surface_traction(contact.surface).to_fixed());
    if mu.to_bits() <= 0 {
        return;
    }

    let v_p2 = vel.saturating_add(ang_vel.cross(r));
    let vn2 = dot_fx_unit(v_p2, n);
    let v_tan = v_p2.saturating_sub(n.scale(vn2));
    let Some(t_hat) = v_tan.try_normalize() else {
        return;
    };

    let vt = dot_fx_unit(v_p2, t_hat);
    if vt.to_bits() <= 0 {
        return;
    }

    let k_t = effective_inv_mass_along_dir(r, t_hat, rot, inv_mass, inv_inertia);
    if k_t <= 0 {
        return;
    }

    let jt_raw_bits = ((vt.to_bits() as i64) << Fixed::FRAC_BITS) / k_t;
    let max_jt = mu.saturating_mul(jn);
    let jt = Fixed::from_bits(saturate_i64_to_i32(jt_raw_bits)).min(max_jt);
    if jt.to_bits() <= 0 {
        return;
    }

    // Oppose tangential motion: J_t = -t_hat * jt.
    let jt_vec = t_hat.scale(jt).saturating_neg();
    *vel = vel.saturating_add(jt_vec.saturating_mul_scalar(inv_mass));
    let d_omega_t = apply_world_inv_inertia(rot, inv_inertia, r.cross(jt_vec));
    *ang_vel = ang_vel.saturating_add(d_omega_t);
}

/// Effective inverse mass `K = inv_mass + (r × dir)^T * I_world^-1 * (r × dir)` in Q16 `i64`.
#[inline]
const fn effective_inv_mass_along_dir(
    r: FxVec3,
    dir: UnitVec3,
    rot: FxQuat,
    inv_mass: Fixed,
    inv_inertia: FxVec3,
) -> i64 {
    let r_cross_d = cross_fx_unit(r, dir);
    let rd_local = rot.conjugate().rotate_vec3(r_cross_d);
    let ax = quad_inv_i_q16(rd_local.x, inv_inertia.x);
    let ay = quad_inv_i_q16(rd_local.y, inv_inertia.y);
    let az = quad_inv_i_q16(rd_local.z, inv_inertia.z);
    (inv_mass.to_bits() as i64)
        .saturating_add(ax)
        .saturating_add(ay)
        .saturating_add(az)
}

#[inline]
const fn quad_inv_i_q16(comp: Fixed, inv_i: Fixed) -> i64 {
    let inv = inv_i.to_bits() as i64;
    if inv <= 0 {
        return 0;
    }
    let c = comp.to_bits().unsigned_abs() as u64;
    // c^2 >> 16 is Q16 squared magnitude; clamp before multiplying by inv_i (Q16).
    let c2_q16 = (c * c) >> Fixed::FRAC_BITS;
    let clamped = if c2_q16 > (1u64 << 31) {
        1u64 << 31
    } else {
        c2_q16
    };
    ((clamped as i64) * inv) >> Fixed::FRAC_BITS
}

/// Order-independent, zero-overshoot, bounded positional depenetration across active contacts.
///
/// Combines per-axis max positive push and min negative push (`max_pos + min_neg`) so coplanar
/// contacts never overshoot and opposing wedged walls cancel symmetrically, then clamps to
/// `max_step`.
fn compute_bounded_depenetration(
    contacts: &[HullContact],
    skin_width: Fixed,
    max_step: Fixed,
) -> FxVec3 {
    if max_step.to_bits() <= 0 {
        return FxVec3::ZERO;
    }
    let mut max_pos = FxVec3::ZERO;
    let mut min_neg = FxVec3::ZERO;
    let mut any_pen = false;

    for c in contacts {
        if c.penetration.to_bits() <= 0 {
            continue;
        }
        any_pen = true;
        let depth = c.penetration.saturating_add(skin_width);
        let p = c.normal.scale(depth);
        if p.x > max_pos.x {
            max_pos.x = p.x;
        }
        if p.y > max_pos.y {
            max_pos.y = p.y;
        }
        if p.z > max_pos.z {
            max_pos.z = p.z;
        }
        if p.x < min_neg.x {
            min_neg.x = p.x;
        }
        if p.y < min_neg.y {
            min_neg.y = p.y;
        }
        if p.z < min_neg.z {
            min_neg.z = p.z;
        }
    }

    if !any_pen {
        return FxVec3::ZERO;
    }

    let combined = max_pos.saturating_add(min_neg);
    clamp_vec_length(combined, max_step)
}

/// Apply bounded local-space gyroscopic coupling and enforce strictly non-increasing
/// rotational kinetic energy (`E_rot_new <= E_rot_old`).
const fn apply_energy_bounded_gyro(
    rot: FxQuat,
    ang_vel: FxVec3,
    inv_inertia: FxVec3,
    max_gyro_accel: Fixed,
) -> (FxVec3, Fixed) {
    let cap = max_gyro_accel.max(Fixed::ZERO);
    let ix = inv_inertia.x.to_bits() as i64;
    let iy = inv_inertia.y.to_bits() as i64;
    let iz = inv_inertia.z.to_bits() as i64;
    if cap.to_bits() == 0 || ix <= 0 || iy <= 0 || iz <= 0 || (ix == iy && iy == iz) {
        return (ang_vel, Fixed::ZERO);
    }

    let w_local = rot.conjugate().rotate_vec3(ang_vel);
    let delta_local = compute_gyro_delta_local(w_local, ix, iy, iz, cap);
    let delta_mag = delta_local.length();
    if delta_mag.to_bits() == 0 {
        return (ang_vel, Fixed::ZERO);
    }

    let e_old = rotational_energy_scaled(w_local, inv_inertia);
    let mut w_new = w_local.saturating_add(delta_local);
    let e_new = rotational_energy_scaled(w_new, inv_inertia);

    if e_new > e_old && e_new > 0 {
        let mut eo = e_old;
        let mut en = e_new;
        while eo >= (1u64 << 32) || en >= (1u64 << 32) {
            eo >>= 1;
            en >>= 1;
        }
        if en > 0 && eo < en {
            let ratio_q32 = (eo << 32) / en;
            let scale_q16 = isqrt_u64(ratio_q32) as u64;
            w_new = scale_vec_toward_zero_q16(w_new, scale_q16);
        }
    }

    (rot.rotate_vec3(w_new), delta_mag)
}

const fn compute_gyro_delta_local(
    w_local: FxVec3,
    ix: i64,
    iy: i64,
    iz: i64,
    cap: Fixed,
) -> FxVec3 {
    let wx = w_local.x.to_bits() as i64;
    let wy = w_local.y.to_bits() as i64;
    let wz = w_local.z.to_bits() as i64;

    // Dimensionless Euler ratios c_x = (Iy - Iz)/Ix = inv_ix/inv_iy - inv_ix/inv_iz, clamped to [-1, 1].
    let cx = clamp_i64(((ix << 16) / iy) - ((ix << 16) / iz), -65_536, 65_536);
    let cy = clamp_i64(((iy << 16) / iz) - ((iy << 16) / ix), -65_536, 65_536);
    let cz = clamp_i64(((iz << 16) / ix) - ((iz << 16) / iy), -65_536, 65_536);

    let wyz = clamp_i64(
        (wy * wz) >> Fixed::FRAC_BITS,
        i32::MIN as i64,
        i32::MAX as i64,
    );
    let wzx = clamp_i64(
        (wz * wx) >> Fixed::FRAC_BITS,
        i32::MIN as i64,
        i32::MAX as i64,
    );
    let wxy = clamp_i64(
        (wx * wy) >> Fixed::FRAC_BITS,
        i32::MIN as i64,
        i32::MAX as i64,
    );

    let dwx = (cx * wyz) >> Fixed::FRAC_BITS;
    let dwy = (cy * wzx) >> Fixed::FRAC_BITS;
    let dwz = (cz * wxy) >> Fixed::FRAC_BITS;

    let raw = FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32(dwx)),
        Fixed::from_bits(saturate_i64_to_i32(dwy)),
        Fixed::from_bits(saturate_i64_to_i32(dwz)),
    );
    clamp_vec_length(raw, cap)
}

const fn rotational_energy_scaled(w_local: FxVec3, inv_inertia: FxVec3) -> u64 {
    axis_rot_energy(w_local.x, inv_inertia.x)
        .saturating_add(axis_rot_energy(w_local.y, inv_inertia.y))
        .saturating_add(axis_rot_energy(w_local.z, inv_inertia.z))
}

#[inline]
const fn axis_rot_energy(w: Fixed, inv_i: Fixed) -> u64 {
    let inv = inv_i.to_bits();
    if inv <= 0 {
        return 0;
    }
    let w_abs = w.to_bits().unsigned_abs() as u64;
    let w2_q16 = (w_abs * w_abs) >> Fixed::FRAC_BITS;
    let inertia_q16 = ((Fixed::SCALE as u64) << 16) / (inv.cast_unsigned() as u64);
    (w2_q16 >> 4).saturating_mul(inertia_q16 >> 4)
}

#[inline]
const fn is_orientation_inverted(rot: FxQuat) -> bool {
    rot.rotate_unit_vec3(UnitVec3::Y).y().to_bits() < 0
}

#[inline]
const fn damp_fixed(v: Fixed, damping: UnitFixed) -> Fixed {
    let d = damping.clamp(UnitFixed::ZERO, UnitFixed::ONE).to_bits() as i64;
    let retain = ((UnitFixed::SCALE as i64) - d).cast_unsigned();
    let raw = v.to_bits() as i64;
    let mag = (raw.unsigned_abs() * retain) >> UnitFixed::FRAC_BITS;
    let signed = if raw < 0 { -(mag as i64) } else { mag as i64 };
    Fixed::from_bits(saturate_i64_to_i32(signed))
}

#[inline]
const fn damp_vec3(v: FxVec3, damping: UnitFixed) -> FxVec3 {
    FxVec3::new(
        damp_fixed(v.x, damping),
        damp_fixed(v.y, damping),
        damp_fixed(v.z, damping),
    )
}

#[inline]
const fn scale_fixed_toward_zero_q16(v: Fixed, scale_q16: u64) -> Fixed {
    let raw = v.to_bits() as i64;
    let mag = (raw.unsigned_abs() * scale_q16) >> Fixed::FRAC_BITS;
    let signed = if raw < 0 { -(mag as i64) } else { mag as i64 };
    Fixed::from_bits(saturate_i64_to_i32(signed))
}

#[inline]
const fn scale_vec_toward_zero_q16(v: FxVec3, scale_q16: u64) -> FxVec3 {
    FxVec3::new(
        scale_fixed_toward_zero_q16(v.x, scale_q16),
        scale_fixed_toward_zero_q16(v.y, scale_q16),
        scale_fixed_toward_zero_q16(v.z, scale_q16),
    )
}

#[inline]
const fn dot_fx_unit(v: FxVec3, u: UnitVec3) -> Fixed {
    let px = ((v.x.to_bits() as i64) * (u.x().to_bits() as i64)) >> UnitFixed::FRAC_BITS;
    let py = ((v.y.to_bits() as i64) * (u.y().to_bits() as i64)) >> UnitFixed::FRAC_BITS;
    let pz = ((v.z.to_bits() as i64) * (u.z().to_bits() as i64)) >> UnitFixed::FRAC_BITS;
    Fixed::from_bits(saturate_i64_to_i32(px + py + pz))
}

#[inline]
const fn cross_fx_unit(a: FxVec3, b: UnitVec3) -> FxVec3 {
    let ax = a.x.to_bits() as i64;
    let ay = a.y.to_bits() as i64;
    let az = a.z.to_bits() as i64;
    let bx = b.x().to_bits() as i64;
    let by = b.y().to_bits() as i64;
    let bz = b.z().to_bits() as i64;

    let cx = ((ay * bz) >> UnitFixed::FRAC_BITS) - ((az * by) >> UnitFixed::FRAC_BITS);
    let cy = ((az * bx) >> UnitFixed::FRAC_BITS) - ((ax * bz) >> UnitFixed::FRAC_BITS);
    let cz = ((ax * by) >> UnitFixed::FRAC_BITS) - ((ay * bx) >> UnitFixed::FRAC_BITS);
    FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32(cx)),
        Fixed::from_bits(saturate_i64_to_i32(cy)),
        Fixed::from_bits(saturate_i64_to_i32(cz)),
    )
}

const fn clamp_vec_length(v: FxVec3, max_len: Fixed) -> FxVec3 {
    let max_bits = max_len.to_bits();
    if max_bits <= 0 {
        return FxVec3::ZERO;
    }
    let max_u64 = max_bits.cast_unsigned() as u64;
    let len_sq = v.length_sq_raw();
    if len_sq <= max_u64 * max_u64 {
        return v;
    }
    let len = isqrt_u64(len_sq) as i64;
    if len <= 0 {
        return FxVec3::ZERO;
    }
    let m = max_bits as i64;
    let sx = ((v.x.to_bits() as i64) * m) / len;
    let sy = ((v.y.to_bits() as i64) * m) / len;
    let sz = ((v.z.to_bits() as i64) * m) / len;
    FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32(sx)),
        Fixed::from_bits(saturate_i64_to_i32(sy)),
        Fixed::from_bits(saturate_i64_to_i32(sz)),
    )
}

#[inline]
const fn div_q16_positive(num_q16: i64, den_q16: i64) -> Fixed {
    if num_q16 <= 0 || den_q16 <= 0 {
        return Fixed::ZERO;
    }
    Fixed::from_bits(saturate_i64_to_i32((num_q16 << Fixed::FRAC_BITS) / den_q16))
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
const fn truncate_u64_to_u32(v: u64) -> u32 {
    let b = v.to_le_bytes();
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
