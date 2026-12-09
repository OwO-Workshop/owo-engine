//! Deterministic Kinematic Character Controller (KCC) with bounded collide-and-slide,
//! step-up clearance, `I2F30` slope threshold, and explicit `.ground` contact-vs-grip split.
//!
//! Zero floats, zero `i128`, zero `HashMap`/`HashSet`, zero per-tick heap allocations;
//! bit-identical across native and `wasm32-unknown-unknown`.

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{Fixed, FxVec3, UnitFixed, UnitVec3, isqrt_u64};

use crate::{ColliderId, ContactFeature, DualBroadphase, QueryHit, Sphere, SurfaceTag};

/// Hard upper bound on collide-and-slide iterations per sub-step.
pub const MAX_SLIDE_ITERATIONS: u8 = 8;

/// Maximum number of simultaneous clip planes tracked during one collide-and-slide pass.
const MAX_CLIP_PLANES: usize = 8;

/// Default walkable slope cosine threshold (`cos(45°) ≈ 0.7071067812` in `I2F30`).
pub const DEFAULT_MAX_SLOPE_COS: UnitFixed = UnitFixed::from_bits(759_250_125);

/// Default minimum traction required for grip (`0.5` in `I2F30`).
pub const DEFAULT_MIN_GRIP_TRACTION: UnitFixed = UnitFixed::HALF;

/// Canonical 8-byte POD player/agent input frame for deterministic simulation ticks.
///
/// Shared across CLI, MCP, WebView, and `SimDriver<W>` worlds (`#[repr(C)]`, zero padding).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
pub struct InputSnapshot {
    /// Bitmask of pressed action buttons (`BUTTON_*`).
    pub buttons: u32,
    /// Normalized lateral movement stick/key axis in `[-32767, 32767]`.
    pub move_x: i16,
    /// Normalized forward/back movement stick/key axis in `[-32767, 32767]`.
    pub move_z: i16,
}

const _: () = assert!(core::mem::size_of::<InputSnapshot>() == 8);

impl InputSnapshot {
    /// Jump action bit.
    pub const BUTTON_JUMP: u32 = 1 << 0;
    /// Sprint action bit.
    pub const BUTTON_SPRINT: u32 = 1 << 1;

    /// Construct an [`InputSnapshot`] from raw button bits and XZ movement axes.
    #[inline]
    pub const fn new(buttons: u32, move_x: i16, move_z: i16) -> Self {
        Self {
            buttons,
            move_x,
            move_z,
        }
    }

    /// Returns `true` iff `button_mask` is set.
    #[inline]
    pub const fn is_pressed(self, button_mask: u32) -> bool {
        (self.buttons & button_mask) != 0
    }

    /// Extract unit-clamped horizontal wish vector `(x, z)` in `I16F16` (`|wish| <= 1.0`).
    pub const fn move_wish_xz(self) -> (Fixed, Fixed) {
        let raw_x = if self.move_x == i16::MIN {
            -32_767i64
        } else {
            self.move_x as i64
        };
        let raw_z = if self.move_z == i16::MIN {
            -32_767i64
        } else {
            self.move_z as i64
        };
        if raw_x == 0 && raw_z == 0 {
            return (Fixed::ZERO, Fixed::ZERO);
        }

        let scale = Fixed::SCALE as i64;
        let mut fx = (raw_x * scale) / 32_767;
        let mut fz = (raw_z * scale) / 32_767;

        let len_sq = fx.unsigned_abs() * fx.unsigned_abs() + fz.unsigned_abs() * fz.unsigned_abs();
        let max_sq = (scale as u64) * (scale as u64);
        if len_sq > max_sq {
            let len = isqrt_u64(len_sq) as i64;
            if len > 0 {
                fx = (fx * scale) / len;
                fz = (fz * scale) / len;
            }
        }
        (
            Fixed::from_bits(saturate_i64_to_i32(fx)),
            Fixed::from_bits(saturate_i64_to_i32(fz)),
        )
    }
}

/// Deterministic `I2F30` traction coefficient in `[0, 1]` keyed by surface dot-tag.
///
/// `.ground` and `.rock` provide full traction (`1.0`); `.ice` (`0.05`) and `.mud` (`0.25`)
/// preserve geometric contact without full grip (contact-vs-grip split).
#[inline]
pub const fn surface_traction(tag: SurfaceTag) -> UnitFixed {
    match tag {
        SurfaceTag::Ground | SurfaceTag::Rock => UnitFixed::ONE,
        SurfaceTag::Wood => UnitFixed::saturating_from_ratio(9, 10),
        SurfaceTag::Sand => UnitFixed::saturating_from_ratio(7, 10),
        SurfaceTag::Snow => UnitFixed::saturating_from_ratio(9, 20),
        SurfaceTag::Mud => UnitFixed::saturating_from_ratio(1, 4),
        SurfaceTag::Ice => UnitFixed::saturating_from_ratio(1, 20),
    }
}

/// Returns `true` iff `normal` meets the `I2F30` walkable slope threshold (`normal.y >= max_slope_cos`).
#[inline]
pub const fn is_walkable_normal(normal: UnitVec3, max_slope_cos: UnitFixed) -> bool {
    normal.y().to_bits() >= max_slope_cos.to_bits()
}

/// Deterministic KCC tuning parameters (all fixed-point per-tick units; zero floats).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KccConfig {
    /// Character collider sphere radius (`I16F16`, local units).
    pub radius: Fixed,
    /// Maximum vertical step-up clearance height (`I16F16`, local units).
    pub step_height: Fixed,
    /// Surface standoff margin to prevent `I16F16` rounding re-penetration (`I16F16`).
    pub skin_width: Fixed,
    /// Downward ground probe distance when checking floor contact (`I16F16`).
    pub ground_snap_distance: Fixed,
    /// Walkable slope threshold `cos(max_slope_angle)` in `I2F30` (`UnitFixed`).
    pub max_slope_cos: UnitFixed,
    /// Minimum surface traction in `I2F30` required to establish grip (`has_grip`).
    pub min_grip_traction: UnitFixed,
    /// Maximum collide-and-slide iterations per sub-step (clamped to `1..=MAX_SLIDE_ITERATIONS`).
    pub max_slide_iterations: u8,
    /// Maximum horizontal walk speed (local units per tick).
    pub max_speed: Fixed,
    /// Sprint speed multiplier (`I16F16`, e.g. `1.5`).
    pub sprint_multiplier: Fixed,
    /// Baseline horizontal acceleration on full-traction `.ground` (units per tick²).
    pub ground_accel: Fixed,
    /// Baseline horizontal braking/friction on full-traction `.ground` (units per tick²).
    pub ground_friction: Fixed,
    /// Horizontal acceleration while airborne (units per tick²).
    pub air_accel: Fixed,
    /// Downward gravitational acceleration (units per tick²).
    pub gravity: Fixed,
    /// Initial upward jump velocity (units per tick).
    pub jump_speed: Fixed,
    /// Terminal downward fall speed (units per tick).
    pub max_fall_speed: Fixed,
    /// Maximum displacement magnitude applied in a single tick (anti-overflow / anti-tunneling guard).
    pub max_displacement_per_tick: Fixed,
}

impl Default for KccConfig {
    fn default() -> Self {
        Self {
            radius: Fixed::from_bits(26_214),              // ~0.40 units
            step_height: Fixed::HALF,                      // 0.50 units
            skin_width: Fixed::from_bits(256),             // 1/256 = 0.00390625 units
            ground_snap_distance: Fixed::from_bits(4_096), // 1/16 = 0.0625 units
            max_slope_cos: DEFAULT_MAX_SLOPE_COS,          // cos(45°) in I2F30
            min_grip_traction: DEFAULT_MIN_GRIP_TRACTION,  // 0.50 in I2F30
            max_slide_iterations: 4,
            max_speed: Fixed::from_bits(8_738), // ~0.1333 units/tick (~8 u/s @ 60 Hz)
            sprint_multiplier: Fixed::from_bits(98_304), // 1.5x
            ground_accel: Fixed::from_bits(2_621), // ~0.04 units/tick²
            ground_friction: Fixed::from_bits(2_621), // ~0.04 units/tick²
            air_accel: Fixed::from_bits(524),   // ~0.008 units/tick²
            gravity: Fixed::from_bits(524),     // ~0.008 units/tick²
            jump_speed: Fixed::from_bits(11_796), // ~0.18 units/tick
            max_fall_speed: Fixed::HALF,        // 0.50 units/tick
            max_displacement_per_tick: Fixed::ONE, // 1.00 unit/tick
        }
    }
}

impl KccConfig {
    #[inline]
    const fn effective_radius(&self) -> Fixed {
        self.radius.max(Fixed::from_bits(64))
    }

    #[inline]
    const fn effective_skin_width(&self) -> Fixed {
        self.skin_width.max(Fixed::from_bits(16))
    }

    #[inline]
    const fn effective_max_iters(&self) -> u8 {
        if self.max_slide_iterations == 0 {
            1
        } else if self.max_slide_iterations > MAX_SLIDE_ITERATIONS {
            MAX_SLIDE_ITERATIONS
        } else {
            self.max_slide_iterations
        }
    }
}

/// 48-byte zero-padding POD KCC state directly embeddable inside a `World` (`SimDriver<W>`).
///
/// Explicitly splits geometric support (`in_contact`) from traction grip (`has_grip`),
/// recording the contacted surface dot-tag and `I2F30` traction factor.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
pub struct KccState {
    pub pos_x: i32,
    pub pos_y: i32,
    pub pos_z: i32,
    pub vel_x: i32,
    pub vel_y: i32,
    pub vel_z: i32,
    pub contact_normal_x: i32,
    pub contact_normal_y: i32,
    pub contact_normal_z: i32,
    pub contact_traction: i32,
    pub flags: u32,
    pub contact_surface: u8,
    pub last_slide_iters: u8,
    pub _pad: [u8; 2],
}

const _: () = assert!(core::mem::size_of::<KccState>() == 48);

const FLAG_IN_CONTACT: u32 = 1 << 0;
const FLAG_HAS_GRIP: u32 = 1 << 1;
const FLAG_STEPPED_UP: u32 = 1 << 2;
const FLAG_DEPENETRATED: u32 = 1 << 3;
const SURFACE_NONE: u8 = 0xFF;

impl KccState {
    /// Construct a fresh airborne [`KccState`] at `position` with zero velocity.
    #[inline]
    pub const fn at(position: FxVec3) -> Self {
        Self {
            pos_x: position.x.to_bits(),
            pos_y: position.y.to_bits(),
            pos_z: position.z.to_bits(),
            vel_x: 0,
            vel_y: 0,
            vel_z: 0,
            contact_normal_x: 0,
            contact_normal_y: UnitFixed::ONE.to_bits(),
            contact_normal_z: 0,
            contact_traction: 0,
            flags: 0,
            contact_surface: SURFACE_NONE,
            last_slide_iters: 0,
            _pad: [0; 2],
        }
    }

    /// Character sphere center position (`I16F16`).
    #[inline]
    pub const fn position(&self) -> FxVec3 {
        FxVec3::new(
            Fixed::from_bits(self.pos_x),
            Fixed::from_bits(self.pos_y),
            Fixed::from_bits(self.pos_z),
        )
    }

    /// Update character sphere center position (`I16F16`).
    #[inline]
    pub fn set_position(&mut self, pos: FxVec3) {
        self.pos_x = pos.x.to_bits();
        self.pos_y = pos.y.to_bits();
        self.pos_z = pos.z.to_bits();
    }

    /// Character velocity in local units per tick (`I16F16`).
    #[inline]
    pub const fn velocity(&self) -> FxVec3 {
        FxVec3::new(
            Fixed::from_bits(self.vel_x),
            Fixed::from_bits(self.vel_y),
            Fixed::from_bits(self.vel_z),
        )
    }

    /// Update character velocity in local units per tick (`I16F16`).
    #[inline]
    pub fn set_velocity(&mut self, vel: FxVec3) {
        self.vel_x = vel.x.to_bits();
        self.vel_y = vel.y.to_bits();
        self.vel_z = vel.z.to_bits();
    }

    /// Returns `true` iff the character is geometrically supported by a walkable surface.
    #[inline]
    pub const fn in_contact(&self) -> bool {
        (self.flags & FLAG_IN_CONTACT) != 0
    }

    /// Returns `true` iff the character has traction grip (`in_contact && traction >= min_grip_traction`).
    #[inline]
    pub const fn has_grip(&self) -> bool {
        (self.flags & FLAG_HAS_GRIP) != 0
    }

    /// Returns `true` iff the most recent tick performed a stair step-up.
    #[inline]
    pub const fn stepped_up(&self) -> bool {
        (self.flags & FLAG_STEPPED_UP) != 0
    }

    /// Returns `true` iff the most recent tick resolved an embedded overlap.
    #[inline]
    pub const fn depenetrated(&self) -> bool {
        (self.flags & FLAG_DEPENETRATED) != 0
    }

    /// Walkable ground surface tag when `in_contact()`, or `None` when airborne / on steep slope.
    #[inline]
    pub const fn contact_surface(&self) -> Option<SurfaceTag> {
        if !self.in_contact() {
            return None;
        }
        SurfaceTag::from_u8(self.contact_surface)
    }

    /// Walkable ground contact normal (`I2F30`) when `in_contact()`, or `None` otherwise.
    #[inline]
    pub const fn contact_normal(&self) -> Option<UnitVec3> {
        if !self.in_contact() {
            return None;
        }
        UnitVec3::from_unit_components(
            UnitFixed::from_bits(self.contact_normal_x),
            UnitFixed::from_bits(self.contact_normal_y),
            UnitFixed::from_bits(self.contact_normal_z),
        )
    }

    /// Raw `I2F30` contact normal components `(x, y, z)` (valid when `in_contact()`).
    #[inline]
    pub const fn contact_normal_raw(&self) -> (UnitFixed, UnitFixed, UnitFixed) {
        (
            UnitFixed::from_bits(self.contact_normal_x),
            UnitFixed::from_bits(self.contact_normal_y),
            UnitFixed::from_bits(self.contact_normal_z),
        )
    }

    /// `I2F30` traction coefficient of the current ground surface (`UnitFixed::ZERO` when airborne).
    #[inline]
    pub const fn contact_traction(&self) -> UnitFixed {
        UnitFixed::from_bits(self.contact_traction)
    }

    /// Number of collide-and-slide iterations used during the most recent horizontal sub-step.
    #[inline]
    pub const fn last_slide_iters(&self) -> u8 {
        self.last_slide_iters
    }

    /// Bounding [`Sphere`] at the current position for `config.radius`.
    #[inline]
    pub const fn sphere(&self, config: &KccConfig) -> Sphere {
        Sphere::new(self.position(), config.effective_radius())
    }

    fn set_ground_contact(
        &mut self,
        normal: UnitVec3,
        surface: SurfaceTag,
        min_grip_traction: UnitFixed,
    ) {
        let traction = surface_traction(surface);
        self.contact_normal_x = normal.x().to_bits();
        self.contact_normal_y = normal.y().to_bits();
        self.contact_normal_z = normal.z().to_bits();
        self.contact_traction = traction.to_bits();
        self.contact_surface = surface.to_u8();
        self.flags |= FLAG_IN_CONTACT;
        if traction.to_bits() >= min_grip_traction.to_bits() {
            self.flags |= FLAG_HAS_GRIP;
        } else {
            self.flags &= !FLAG_HAS_GRIP;
        }
    }

    fn clear_ground_contact(&mut self) {
        self.contact_normal_x = 0;
        self.contact_normal_y = UnitFixed::ONE.to_bits();
        self.contact_normal_z = 0;
        self.contact_traction = 0;
        self.contact_surface = SURFACE_NONE;
        self.flags &= !(FLAG_IN_CONTACT | FLAG_HAS_GRIP);
    }
}

/// Diagnostic summary returned by [`step_kcc`] for telemetry, tests, and fuzz assertions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KccStepReport {
    /// Slide iterations executed during the horizontal pass (`<= config.max_slide_iterations`).
    pub horizontal_slide_iters: u8,
    /// Slide iterations executed during the vertical pass (`<= config.max_slide_iterations`).
    pub vertical_slide_iters: u8,
    /// Whether a stair step-up succeeded on this tick.
    pub stepped_up: bool,
    /// Whether an embedded overlap was depenetrated on this tick.
    pub depenetrated: bool,
    /// Earliest collider hit during the tick, if any.
    pub primary_collider: Option<ColliderId>,
}

/// Low-level result of [`move_and_slide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlideOutcome {
    pub position: FxVec3,
    pub remaining: FxVec3,
    pub iterations: u8,
    pub hit_count: u8,
    pub depenetrated: bool,
    pub first_hit: Option<QueryHit>,
    pub last_hit: Option<QueryHit>,
    pub hit_non_walkable: bool,
    wall_planes: [UnitVec3; MAX_CLIP_PLANES],
    wall_plane_count: u8,
}

/// Advance `state` by one deterministic tick using `input` and the stateless `PHYS-02` [`DualBroadphase`].
///
/// Enforces:
/// - Explicit contact-vs-grip split keyed by `.ground` surface dot-tag traction
/// - Bounded collide-and-slide with multi-plane crease clipping (zero corner/acute-crevice bounce)
/// - Step-up clearance (upward ceiling check + greater horizontal progress + walkable landing)
/// - `I2F30` slope threshold (`normal.y >= config.max_slope_cos`)
pub fn step_kcc(
    state: &mut KccState,
    config: &KccConfig,
    input: &InputSnapshot,
    broadphase: &DualBroadphase<'_>,
) -> KccStepReport {
    state.flags &= !(FLAG_STEPPED_UP | FLAG_DEPENETRATED);

    let was_in_contact = state.in_contact();
    let was_has_grip = state.has_grip();
    let prev_normal = if was_in_contact {
        let (nx, ny, nz) = state.contact_normal_raw();
        Some((nx, ny, nz))
    } else {
        None
    };

    // 1. Update velocity from canonical InputSnapshot using explicit contact-vs-grip split.
    let mut vel = state.velocity();
    let (wish_x, wish_z) = input.move_wish_xz();
    let top_speed = if input.is_pressed(InputSnapshot::BUTTON_SPRINT) {
        config.max_speed.saturating_mul(config.sprint_multiplier)
    } else {
        config.max_speed
    };
    let target_vx = wish_x.saturating_mul(top_speed);
    let target_vz = wish_z.saturating_mul(top_speed);

    let mut jumped = false;
    if was_in_contact {
        let traction = state.contact_traction();
        if wish_x != Fixed::ZERO || wish_z != Fixed::ZERO {
            // Effective acceleration scales by surface traction (minimum 1 LSB so low-grip can still steer).
            let accel = traction
                .saturating_mul_fixed(config.ground_accel)
                .max(Fixed::from_bits(1));
            let (nvx, nvz) = approach_xz(vel.x, vel.z, target_vx, target_vz, accel);
            vel.x = nvx;
            vel.z = nvz;
        } else {
            // Braking/friction scales by surface traction: .ground stops fast, .ice glides.
            let friction = traction.saturating_mul_fixed(config.ground_friction);
            let (nvx, nvz) = approach_xz(vel.x, vel.z, Fixed::ZERO, Fixed::ZERO, friction);
            vel.x = nvx;
            vel.z = nvz;
        }

        // Contact-vs-grip slope split: without grip on a tilted walkable surface, gravity slides downhill.
        if !was_has_grip
            && let Some((nx, ny, nz)) = prev_normal
            && ny.to_bits() < UnitFixed::ONE.to_bits()
        {
            // Downhill tangential projection of (0, -g, 0) onto plane normal n is:
            // g_tan = (0, -g, 0) - dot((0, -g, 0), n) * n = (g * ny * nx, ..., g * ny * nz).
            let g_ny = ny.saturating_mul_fixed(config.gravity);
            vel.x = vel.x.saturating_add(nx.saturating_mul_fixed(g_ny));
            vel.z = vel.z.saturating_add(nz.saturating_mul_fixed(g_ny));
        }

        if input.is_pressed(InputSnapshot::BUTTON_JUMP) {
            vel.y = config.jump_speed;
            state.clear_ground_contact();
            jumped = true;
        } else {
            vel.y = vel.y.max(Fixed::ZERO);
        }
    } else {
        if wish_x != Fixed::ZERO || wish_z != Fixed::ZERO {
            let (nvx, nvz) = approach_xz(vel.x, vel.z, target_vx, target_vz, config.air_accel);
            vel.x = nvx;
            vel.z = nvz;
        }
        vel.y = vel
            .y
            .saturating_sub(config.gravity)
            .max(config.max_fall_speed.saturating_neg());
    }

    // Clamp displacement to prevent fixed-point overflow drift.
    let max_disp = config.max_displacement_per_tick.max(Fixed::from_bits(64));
    vel = clamp_vec_length(vel, max_disp);

    let start_pos = state.position();
    let mut pos = start_pos;
    let mut depenetrated = false;
    let mut stepped_up = false;
    let mut primary_collider: Option<ColliderId> = None;

    // 2. Horizontal collide-and-slide (+ step-up clearance when grounded and blocked by non-walkable riser).
    let raw_horiz = FxVec3::new(vel.x, Fixed::ZERO, vel.z);
    let horiz_delta = if was_in_contact && !jumped && was_has_grip {
        if let Some((nx, ny, nz)) = prev_normal {
            project_horizontal_onto_slope(raw_horiz, nx, ny, nz)
        } else {
            raw_horiz
        }
    } else {
        raw_horiz
    };

    let horiz_outcome = move_and_slide(pos, horiz_delta, config, broadphase);
    depenetrated |= horiz_outcome.depenetrated;
    if let Some(hit) = horiz_outcome.first_hit {
        primary_collider = Some(hit.collider);
    }

    let mut chosen_pos = horiz_outcome.position;
    let horiz_iters = horiz_outcome.iterations;
    let mut step_landing_hit: Option<QueryHit> = None;

    // Attempt step-up if grounded (not jumping), hit a non-walkable wall/riser, and step_height > 0.
    if was_in_contact
        && !jumped
        && horiz_outcome.hit_non_walkable
        && config.step_height > Fixed::ZERO
        && (raw_horiz.x != Fixed::ZERO || raw_horiz.z != Fixed::ZERO)
        && let Some((stepped_pos, landing_hit, step_depen)) =
            try_step_up(pos, chosen_pos, raw_horiz, config, broadphase)
    {
        chosen_pos = stepped_pos;
        step_landing_hit = Some(landing_hit);
        stepped_up = true;
        depenetrated |= step_depen;
        primary_collider = Some(landing_hit.collider);
    }

    // If horizontal motion was blocked by non-walkable wall(s) without stepping up, clip velocity
    // against all non-walkable planes accumulated during the slide pass.
    if !stepped_up && horiz_outcome.wall_plane_count > 0 {
        let count = usize::from(horiz_outcome.wall_plane_count);
        let h_vel = FxVec3::new(vel.x, Fixed::ZERO, vel.z);
        let clipped_v = clip_against_planes(h_vel, &horiz_outcome.wall_planes[..count], h_vel);
        vel.x = clipped_v.x;
        vel.z = clipped_v.z;
    }

    pos = chosen_pos;

    // 3. Vertical collide-and-slide (gravity / jump / steep slope slide) + ground probe.
    let mut vert_iters = 0u8;
    if stepped_up {
        if let Some(landing) = step_landing_hit {
            state.set_ground_contact(landing.normal, landing.surface, config.min_grip_traction);
            vel.y = Fixed::ZERO;
        }
    } else {
        let vert_delta = FxVec3::new(Fixed::ZERO, vel.y, Fixed::ZERO);
        let vert_outcome = move_and_slide(pos, vert_delta, config, broadphase);
        pos = vert_outcome.position;
        vert_iters = vert_outcome.iterations;
        depenetrated |= vert_outcome.depenetrated;
        if primary_collider.is_none()
            && let Some(hit) = vert_outcome.first_hit
        {
            primary_collider = Some(hit.collider);
        }

        // Ceiling bump stops upward velocity.
        if vel.y > Fixed::ZERO
            && let Some(hit) = vert_outcome.first_hit
            && hit.normal.y().to_bits() < 0
        {
            vel.y = Fixed::ZERO;
        }

        // Check ground contact via downward probe when not rising.
        // Inset probe sphere radius by skin_width (and extend probe distance by skin_width)
        // so a flush vertical wall cannot hijack the downward floor probe at toi == 0.
        if !jumped && vel.y <= Fixed::ZERO {
            let skin = config.effective_skin_width();
            let radius = config.effective_radius();
            let probe_radius = radius.saturating_sub(skin).max(Fixed::from_bits(16));
            let inset = radius.saturating_sub(probe_radius);
            let probe_dist = config.ground_snap_distance.max(skin).saturating_add(inset);
            let probe_delta = FxVec3::new(Fixed::ZERO, probe_dist.saturating_neg(), Fixed::ZERO);
            let sphere = Sphere::new(pos, probe_radius);
            let ground_hit = broadphase.sweep(sphere, probe_delta);

            if let Some(hit) = ground_hit {
                if primary_collider.is_none() {
                    primary_collider = Some(hit.collider);
                }
                if is_walkable_normal(hit.normal, config.max_slope_cos) {
                    if hit.penetration > Fixed::ZERO {
                        let push = hit.penetration.saturating_add(inset).saturating_add(skin);
                        pos = pos.saturating_add(hit.normal.scale(push));
                        depenetrated = true;
                    } else {
                        let (snapped, _) =
                            safe_advance(pos, probe_delta, hit.toi, inset.saturating_add(skin));
                        if snapped.y < pos.y {
                            pos = snapped;
                        } else if hit.toi.to_bits() == 0 {
                            // Separate exact tangency at t = 0 so next horizontal sweep never stalls.
                            pos = pos.saturating_add(hit.normal.scale(skin));
                        }
                    }
                    state.set_ground_contact(hit.normal, hit.surface, config.min_grip_traction);
                    vel.y = Fixed::ZERO;
                } else {
                    // Steep non-walkable slope: explicitly NO ground contact and NO grip.
                    state.clear_ground_contact();
                    if hit.penetration > Fixed::ZERO {
                        let push = hit.penetration.saturating_add(inset).saturating_add(skin);
                        pos = pos.saturating_add(hit.normal.scale(push));
                        depenetrated = true;
                    }
                    let slid = clip_velocity_fx(vel, hit.normal);
                    vel = slid;
                }
            } else {
                state.clear_ground_contact();
            }
        } else {
            state.clear_ground_contact();
        }
    }

    state.set_position(pos);
    state.set_velocity(vel);
    state.last_slide_iters = horiz_iters;
    if stepped_up {
        state.flags |= FLAG_STEPPED_UP;
    }
    if depenetrated {
        state.flags |= FLAG_DEPENETRATED;
    }

    KccStepReport {
        horizontal_slide_iters: horiz_iters,
        vertical_slide_iters: vert_iters,
        stepped_up,
        depenetrated,
        primary_collider,
    }
}

/// Bounded deterministic collide-and-slide sweep with multi-plane crease clipping.
///
/// Guarantees:
/// - Executes at most `config.max_slide_iterations` sweeps (`<= MAX_SLIDE_ITERATIONS`).
/// - Handles corner wedges ($90^\circ$) and acute crevices ($< 90^\circ$) without oscillation
///   or rebound by clipping against accumulated contact planes and their pairwise crease line.
/// - Zero floats, zero `i128`, zero heap allocations.
pub fn move_and_slide(
    start: FxVec3,
    delta: FxVec3,
    config: &KccConfig,
    broadphase: &DualBroadphase<'_>,
) -> SlideOutcome {
    let max_iters = config.effective_max_iters();
    let radius = config.effective_radius();
    let skin = config.effective_skin_width();

    let mut pos = start;
    let mut remaining = delta;
    let mut planes = [UnitVec3::Y; MAX_CLIP_PLANES];
    let mut plane_count = 0usize;
    let mut wall_planes = [UnitVec3::Y; MAX_CLIP_PLANES];
    let mut wall_plane_count = 0usize;
    let mut iterations = 0u8;
    let mut hit_count = 0u8;
    let mut depenetrated = false;
    let mut first_hit: Option<QueryHit> = None;
    let mut last_hit: Option<QueryHit> = None;
    let mut hit_non_walkable = false;

    while iterations < max_iters {
        if remaining == FxVec3::ZERO {
            break;
        }
        iterations = iterations.saturating_add(1);

        let sphere = Sphere::new(pos, radius);
        let Some(hit) = broadphase.sweep(sphere, remaining) else {
            pos = pos.saturating_add(remaining);
            remaining = FxVec3::ZERO;
            break;
        };

        hit_count = hit_count.saturating_add(1);
        if first_hit.is_none() {
            first_hit = Some(hit);
        }
        last_hit = Some(hit);
        if !is_walkable_normal(hit.normal, config.max_slope_cos) {
            hit_non_walkable = true;
            if wall_plane_count < MAX_CLIP_PLANES
                && !has_similar_plane(&wall_planes[..wall_plane_count], hit.normal)
            {
                wall_planes[wall_plane_count] = hit.normal;
                wall_plane_count += 1;
            }
        }

        if hit.penetration > Fixed::ZERO || hit.toi.to_bits() == 0 {
            // Embedded or exactly tangent at t = 0: separate by penetration + skin_width so
            // tangential sweeps never stall on zero-TOI surface grazing.
            let push = hit.penetration.saturating_add(skin);
            pos = pos.saturating_add(hit.normal.scale(push));
            if hit.penetration > Fixed::ZERO {
                depenetrated = true;
            }
        } else {
            let (next_pos, rem_after) = safe_advance(pos, remaining, hit.toi, skin);
            pos = next_pos;
            remaining = rem_after;
        }

        // Record contact plane (deduplicated against near-identical existing planes).
        if plane_count < MAX_CLIP_PLANES && !has_similar_plane(&planes[..plane_count], hit.normal) {
            planes[plane_count] = hit.normal;
            plane_count += 1;
        }

        // Clip remaining displacement against the new plane and all prior planes (2-plane crease / 3-plane lock).
        remaining = clip_against_planes(remaining, &planes[..plane_count], delta);
        if remaining == FxVec3::ZERO {
            break;
        }
    }

    SlideOutcome {
        position: pos,
        remaining,
        iterations,
        hit_count,
        depenetrated,
        first_hit,
        last_hit,
        hit_non_walkable,
        wall_planes,
        wall_plane_count: u8::try_from(wall_plane_count).unwrap_or(MAX_SLIDE_ITERATIONS),
    }
}

/// Attempt a bounded stair step-up from `start_pos` given the un-stepped result `unstepped_pos`.
///
/// Succeeds iff:
/// 1. Upward sweep clears enough height (respects ceilings).
/// 2. Horizontal sweep at the lifted height achieves strictly greater horizontal progress.
/// 3. Downward sweep lands on a walkable surface (`normal.y >= config.max_slope_cos`).
fn try_step_up(
    start_pos: FxVec3,
    unstepped_pos: FxVec3,
    horiz_delta: FxVec3,
    config: &KccConfig,
    broadphase: &DualBroadphase<'_>,
) -> Option<(FxVec3, QueryHit, bool)> {
    let radius = config.effective_radius();
    let skin = config.effective_skin_width();
    let up_delta = FxVec3::new(Fixed::ZERO, config.step_height, Fixed::ZERO);

    // 1. Upward clearance sweep (stops at ceilings).
    let up_sphere = Sphere::new(start_pos, radius);
    let lifted_pos = match broadphase.sweep(up_sphere, up_delta) {
        None => start_pos.saturating_add(up_delta),
        Some(ceil_hit) => {
            if ceil_hit.penetration > Fixed::ZERO || ceil_hit.toi.to_bits() == 0 {
                return None;
            }
            let (p, _) = safe_advance(start_pos, up_delta, ceil_hit.toi, skin);
            p
        }
    };

    let actual_lift = lifted_pos.y.saturating_sub(start_pos.y);
    if actual_lift <= skin {
        return None;
    }

    // 2. Horizontal sweep at lifted height (bounded to at most 2 slide iterations).
    let mut step_cfg = *config;
    step_cfg.max_slide_iterations = config.effective_max_iters().min(2);
    let lifted_slide = move_and_slide(lifted_pos, horiz_delta, &step_cfg, broadphase);
    let advanced_pos = lifted_slide.position;

    // Require strictly greater horizontal progress than the un-stepped slide.
    let unstepped_prog_sq = horiz_dist_sq_u64(start_pos, unstepped_pos);
    let stepped_prog_sq = horiz_dist_sq_u64(start_pos, advanced_pos);
    if stepped_prog_sq <= unstepped_prog_sq {
        return None;
    }

    // 3. Downward snap sweep to land on the step tread.
    let down_dist = actual_lift.saturating_add(skin);
    let down_delta = FxVec3::new(Fixed::ZERO, down_dist.saturating_neg(), Fixed::ZERO);
    let down_sphere = Sphere::new(advanced_pos, radius);
    let mut landing_hit = broadphase.sweep(down_sphere, down_delta)?;

    if landing_hit.penetration > Fixed::ZERO || landing_hit.normal.y().to_bits() <= 0 {
        return None;
    }

    // If the rounded sphere touches a stair lip (Edge/Vertex), verify the tread surface just
    // past the lip with a vertical raycast so flat treads pass while steep knife-edges reject.
    if !is_walkable_normal(landing_hit.normal, config.max_slope_cos) {
        if landing_hit.feature == ContactFeature::Face {
            return None;
        }
        let h_dir = UnitVec3::from_fx_vec3(FxVec3::new(horiz_delta.x, Fixed::ZERO, horiz_delta.z))?;
        let probe_nudge = skin.saturating_mul(Fixed::from_int(2));
        let ray_origin = FxVec3::new(
            landing_hit
                .point
                .x
                .saturating_add(h_dir.x().saturating_mul_fixed(probe_nudge)),
            landing_hit.point.y.saturating_add(probe_nudge),
            landing_hit
                .point
                .z
                .saturating_add(h_dir.z().saturating_mul_fixed(probe_nudge)),
        );
        let ray_delta = FxVec3::new(
            Fixed::ZERO,
            probe_nudge
                .saturating_mul(Fixed::from_int(2))
                .saturating_neg(),
            Fixed::ZERO,
        );
        let tread_hit = broadphase.raycast(ray_origin, ray_delta)?;
        if !is_walkable_normal(tread_hit.normal, config.max_slope_cos) {
            return None;
        }
        landing_hit.normal = tread_hit.normal;
        landing_hit.surface = tread_hit.surface;
    }

    // Ensure available headroom under any ceiling is sufficient to stand on the step tread.
    if lifted_pos.y < landing_hit.point.y.saturating_add(radius) {
        return None;
    }

    let (landed_pos, _) = safe_advance(advanced_pos, down_delta, landing_hit.toi, skin);
    // Reject if the landed position is not actually higher than start_pos (not a real step-up).
    if landed_pos.y <= start_pos.y {
        return None;
    }

    Some((landed_pos, landing_hit, lifted_slide.depenetrated))
}

// ---------------------------------------------------------------------------
// Exact i64 fixed-point vector & plane-clipping helpers (zero floats, zero i128)
// ---------------------------------------------------------------------------

#[inline]
const fn saturate_i64_to_i32(v: i64) -> i32 {
    let clamped = if v > i32::MAX as i64 {
        i32::MAX as i64
    } else if v < i32::MIN as i64 {
        i32::MIN as i64
    } else {
        v
    };
    let b = clamped.to_le_bytes();
    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Exact `dot(v, n)` returning `I16F16` bits as `i64` (never overflows `i64`).
#[inline]
const fn dot_fx_unit_i64(v: FxVec3, n: UnitVec3) -> i64 {
    let px = ((v.x.to_bits() as i64) * (n.x().to_bits() as i64)) >> UnitFixed::FRAC_BITS;
    let py = ((v.y.to_bits() as i64) * (n.y().to_bits() as i64)) >> UnitFixed::FRAC_BITS;
    let pz = ((v.z.to_bits() as i64) * (n.z().to_bits() as i64)) >> UnitFixed::FRAC_BITS;
    px + py + pz
}

/// Dot product of two `FxVec3` vectors in `i64` (used only for sign checks; shifts only when needed).
#[inline]
const fn dot_fx_sign_i64(a: FxVec3, b: FxVec3) -> i64 {
    let ax = a.x.to_bits() as i64;
    let ay = a.y.to_bits() as i64;
    let az = a.z.to_bits() as i64;
    let bx = b.x.to_bits() as i64;
    let by = b.y.to_bits() as i64;
    let bz = b.z.to_bits() as i64;

    let max_a = max_u64(
        ax.unsigned_abs(),
        max_u64(ay.unsigned_abs(), az.unsigned_abs()),
    );
    let max_b = max_u64(
        bx.unsigned_abs(),
        max_u64(by.unsigned_abs(), bz.unsigned_abs()),
    );
    let shift = if max_u64(max_a, max_b) > (1u64 << 29) {
        2
    } else {
        0
    };
    (ax >> shift) * (bx >> shift) + (ay >> shift) * (by >> shift) + (az >> shift) * (bz >> shift)
}

#[inline]
const fn max_u64(a: u64, b: u64) -> u64 {
    if a >= b { a } else { b }
}

/// Normalized cross product of two [`UnitVec3`]s (`None` if parallel or anti-parallel).
fn cross_unit_vectors(a: UnitVec3, b: UnitVec3) -> Option<UnitVec3> {
    // Shift right by 2 so components fit in [-2^28, 2^28] and products stay <= 2^56 << i64::MAX.
    let ax = (a.x().to_bits() as i64) >> 2;
    let ay = (a.y().to_bits() as i64) >> 2;
    let az = (a.z().to_bits() as i64) >> 2;
    let bx = (b.x().to_bits() as i64) >> 2;
    let by = (b.y().to_bits() as i64) >> 2;
    let bz = (b.z().to_bits() as i64) >> 2;

    let cx = ay * bz - az * by;
    let cy = az * bx - ax * bz;
    let cz = ax * by - ay * bx;

    let max_abs = cx
        .unsigned_abs()
        .max(cy.unsigned_abs())
        .max(cz.unsigned_abs());
    if max_abs == 0 {
        return None;
    }

    // Shift down into i32 range preserving up to 30 bits of precision for UnitVec3::from_fx_vec3.
    let lz = max_abs.leading_zeros();
    let rshift = 34u32.saturating_sub(lz);
    let sx = saturate_i64_to_i32(cx >> rshift);
    let sy = saturate_i64_to_i32(cy >> rshift);
    let sz = saturate_i64_to_i32(cz >> rshift);

    UnitVec3::from_fx_vec3(FxVec3::new(
        Fixed::from_bits(sx),
        Fixed::from_bits(sy),
        Fixed::from_bits(sz),
    ))
}

/// Remove the component of `v` pointing into plane `n` (with 1-LSB outward bias to prevent re-penetration).
#[inline]
const fn clip_velocity_fx(v: FxVec3, n: UnitVec3) -> FxVec3 {
    let vn = dot_fx_unit_i64(v, n);
    if vn >= 0 {
        return v;
    }
    let vn_biased = vn - 1;
    let rx =
        (v.x.to_bits() as i64) - ((vn_biased * (n.x().to_bits() as i64)) >> UnitFixed::FRAC_BITS);
    let ry =
        (v.y.to_bits() as i64) - ((vn_biased * (n.y().to_bits() as i64)) >> UnitFixed::FRAC_BITS);
    let rz =
        (v.z.to_bits() as i64) - ((vn_biased * (n.z().to_bits() as i64)) >> UnitFixed::FRAC_BITS);
    FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32(rx)),
        Fixed::from_bits(saturate_i64_to_i32(ry)),
        Fixed::from_bits(saturate_i64_to_i32(rz)),
    )
}

/// Returns `true` if `planes` already contains a normal nearly parallel to `n` (`dot > 0.999`).
#[inline]
fn has_similar_plane(planes: &[UnitVec3], n: UnitVec3) -> bool {
    const SIMILAR_COS: i32 = UnitFixed::SCALE - 1_073_742; // ~0.999 in I2F30
    planes.iter().any(|&p| p.dot(n).to_bits() >= SIMILAR_COS)
}

/// Multi-plane Quake/Source-style crease clipper:
/// - Clips `v` against the latest plane.
/// - If that violates any earlier plane, projects onto their pairwise crease line `cross(p_i, p_j)`.
/// - If the crease vector violates a third plane (or reverses against `original_delta`), returns `ZERO`.
fn clip_against_planes(v: FxVec3, planes: &[UnitVec3], original_delta: FxVec3) -> FxVec3 {
    if planes.is_empty() {
        return v;
    }

    let last = planes[planes.len() - 1];
    let mut clipped = clip_velocity_fx(v, last);

    // Prevent acute-crevice ping-pong rebound opposite the original travel direction.
    if dot_fx_sign_i64(clipped, original_delta) <= 0 {
        return FxVec3::ZERO;
    }

    for i in 0..planes.len() {
        if dot_fx_unit_i64(clipped, planes[i]) < 0 {
            // Try sliding along the crease between planes[i] and every other plane.
            let mut resolved = false;
            for j in 0..planes.len() {
                if i == j {
                    continue;
                }
                let Some(crease) = cross_unit_vectors(planes[i], planes[j]) else {
                    continue;
                };
                let proj = dot_fx_unit_i64(v, crease);
                let candidate = crease.scale(Fixed::from_bits(saturate_i64_to_i32(proj)));
                if candidate == FxVec3::ZERO {
                    continue;
                }
                if dot_fx_sign_i64(candidate, original_delta) <= 0 {
                    continue;
                }
                // Verify candidate satisfies every active plane (allowing 2 LSBs of Q30->Q16 truncation).
                let valid = planes.iter().all(|&p| dot_fx_unit_i64(candidate, p) >= -2);
                if valid {
                    clipped = candidate;
                    resolved = true;
                    break;
                }
            }
            if !resolved {
                return FxVec3::ZERO;
            }
        }
    }

    clipped
}

/// Advance `pos` along `delta` up to `toi`, backing off by `skin_width` along `delta` so the
/// sphere remains strictly outside the contacted surface.
fn safe_advance(pos: FxVec3, delta: FxVec3, toi: UnitFixed, skin_width: Fixed) -> (FxVec3, FxVec3) {
    let dx = delta.x.to_bits() as i64;
    let dy = delta.y.to_bits() as i64;
    let dz = delta.z.to_bits() as i64;
    let len_sq = dx.unsigned_abs() * dx.unsigned_abs()
        + dy.unsigned_abs() * dy.unsigned_abs()
        + dz.unsigned_abs() * dz.unsigned_abs();
    let delta_len = isqrt_u64(len_sq) as i64;
    if delta_len <= 0 {
        return (pos, delta);
    }

    let toi_bits = toi.to_bits().max(0) as i64;
    let hit_dist = (delta_len * toi_bits) >> UnitFixed::FRAC_BITS;
    let skin_bits = skin_width.to_bits().max(0) as i64;
    let safe_dist = hit_dist.saturating_sub(skin_bits).max(0);
    if safe_dist == 0 {
        return (pos, delta);
    }

    let tx = (dx * safe_dist) / delta_len;
    let ty = (dy * safe_dist) / delta_len;
    let tz = (dz * safe_dist) / delta_len;
    let travel = FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32(tx)),
        Fixed::from_bits(saturate_i64_to_i32(ty)),
        Fixed::from_bits(saturate_i64_to_i32(tz)),
    );
    (pos.saturating_add(travel), delta.saturating_sub(travel))
}

/// Project horizontal movement `(dx, 0, dz)` onto a walkable ground plane `(nx, ny, nz)` so
/// climbing walkable ramps stays aligned with the slope surface.
fn project_horizontal_onto_slope(
    horiz: FxVec3,
    nx: UnitFixed,
    ny: UnitFixed,
    nz: UnitFixed,
) -> FxVec3 {
    if ny.to_bits() <= 0 || (nx == UnitFixed::ZERO && nz == UnitFixed::ZERO) {
        return horiz;
    }
    let hx = horiz.x.to_bits() as i64;
    let hz = horiz.z.to_bits() as i64;
    // Solve nx * hx + ny * hy + nz * hz = 0  =>  hy = -(nx * hx + nz * hz) / ny.
    let num = -(hx * (nx.to_bits() as i64) + hz * (nz.to_bits() as i64));
    let hy = num / (ny.to_bits() as i64);
    FxVec3::new(horiz.x, Fixed::from_bits(saturate_i64_to_i32(hy)), horiz.z)
}

/// Move `(vx, vz)` toward `(tx, tz)` by at most `max_delta` in Euclidean `I16F16` length.
fn approach_xz(vx: Fixed, vz: Fixed, tx: Fixed, tz: Fixed, max_delta: Fixed) -> (Fixed, Fixed) {
    let step = max_delta.to_bits().max(0) as i64;
    if step == 0 {
        return (vx, vz);
    }
    let dx = (tx.to_bits() as i64) - (vx.to_bits() as i64);
    let dz = (tz.to_bits() as i64) - (vz.to_bits() as i64);
    // Scale down by 1 bit if |delta| >= 2^31 so dx^2 + dz^2 and dx * step never overflow u64/i64.
    let shift = if dx.unsigned_abs().max(dz.unsigned_abs()) >= (1u64 << 31) {
        1
    } else {
        0
    };
    let sdx = dx >> shift;
    let sdz = dz >> shift;
    let dist_sq = sdx.unsigned_abs() * sdx.unsigned_abs() + sdz.unsigned_abs() * sdz.unsigned_abs();
    let dist = (isqrt_u64(dist_sq) as i64) << shift;
    if dist <= step {
        return (tx, tz);
    }
    let sdist = dist >> shift;
    if sdist <= 0 {
        return (tx, tz);
    }
    let nx = (vx.to_bits() as i64) + (sdx * step) / sdist;
    let nz = (vz.to_bits() as i64) + (sdz * step) / sdist;
    (
        Fixed::from_bits(saturate_i64_to_i32(nx)),
        Fixed::from_bits(saturate_i64_to_i32(nz)),
    )
}

/// Clamp 3D vector length to `max_len` in exact `i64` arithmetic.
fn clamp_vec_length(v: FxVec3, max_len: Fixed) -> FxVec3 {
    let limit = max_len.to_bits().max(0) as i64;
    if limit == 0 {
        return FxVec3::ZERO;
    }
    let vx = v.x.to_bits() as i64;
    let vy = v.y.to_bits() as i64;
    let vz = v.z.to_bits() as i64;
    let len_sq = vx.unsigned_abs() * vx.unsigned_abs()
        + vy.unsigned_abs() * vy.unsigned_abs()
        + vz.unsigned_abs() * vz.unsigned_abs();
    let len = isqrt_u64(len_sq) as i64;
    if len <= limit {
        return v;
    }
    FxVec3::new(
        Fixed::from_bits(saturate_i64_to_i32((vx * limit) / len)),
        Fixed::from_bits(saturate_i64_to_i32((vy * limit) / len)),
        Fixed::from_bits(saturate_i64_to_i32((vz * limit) / len)),
    )
}

#[inline]
const fn horiz_dist_sq_u64(a: FxVec3, b: FxVec3) -> u64 {
    let dx = ((b.x.to_bits() as i64) - (a.x.to_bits() as i64)).unsigned_abs();
    let dz = ((b.z.to_bits() as i64) - (a.z.to_bits() as i64)).unsigned_abs();
    dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz))
}
