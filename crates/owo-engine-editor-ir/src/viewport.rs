//! Deterministic integer raycast picking, fixed-point-snapped 3D gizmo quantization,
//! and ADR-0001 Path B (`OwO Mux` Docked 120 Hz Metal Stage) viewport state & frame pacing.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::bus::EditorCommand;
use crate::ir::{
    ComponentIr, EntityIr, IrFixedVec3, IrWorldVec3, MAX_LOCAL_COORD_BITS, SceneIr, TransformIr,
};

/// Default picking half-extent (`1.0` world unit in `I48F16` bits) when an entity has no collider.
pub const DEFAULT_PICK_HALF_EXTENT_BITS: i64 = 1 << 16;
/// Minimum allowed gizmo scale per axis (`0.0625` in `I16F16` bits).
pub const MIN_GIZMO_SCALE_BITS: i32 = 4_096;
/// Maximum allowed gizmo scale per axis (`16.0` in `I16F16` bits).
pub const MAX_GIZMO_SCALE_BITS: i32 = 16 << 16;
/// Default translation snap increment (`0.25` world units in `I48F16` bits).
pub const DEFAULT_TRANSLATE_SNAP_BITS: i64 = 1 << 14;
/// Default rotation snap increment (`22.5 deg` = 1/16 turn in `u32` BAM).
pub const DEFAULT_ROTATE_SNAP_BAM: u32 = 1 << 28;
/// Default scale snap increment (`0.25` in `I16F16` bits).
pub const DEFAULT_SCALE_SNAP_BITS: i32 = 1 << 14;
/// 60 Hz frame budget in integer microseconds (`16,667 us`).
pub const FRAME_BUDGET_60HZ_US: u32 = 16_667;
/// 120 Hz frame budget in integer microseconds (`8,333 us`).
pub const FRAME_BUDGET_120HZ_US: u32 = 8_333;
/// Maximum HiDPI backing scale in milli-units (`4.0x` = `4000`).
pub const MAX_BACKING_SCALE_MILLI: u32 = 4_000;
/// Minimum HiDPI backing scale in milli-units (`1.0x` = `1000`).
pub const MIN_BACKING_SCALE_MILLI: u32 = 1_000;
/// Maximum supported viewport logical dimension in pixels.
pub const MAX_VIEWPORT_DIM_PX: u32 = 16_384;

/// Integer ray in `I48F16` world origin + `I16F16` direction bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IntRay {
    pub origin: IrWorldVec3,
    pub direction: IrFixedVec3,
}

impl IntRay {
    #[inline]
    pub const fn new(origin: IrWorldVec3, direction: IrFixedVec3) -> Self {
        Self { origin, direction }
    }
}

/// Axis-aligned bounding box in `I48F16` raw bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IntAabb {
    pub min: IrWorldVec3,
    pub max: IrWorldVec3,
}

impl IntAabb {
    /// Derive a deterministic picking AABB for `entity` from its transform and collider/trigger.
    pub fn from_entity(entity: &EntityIr) -> Self {
        let base_half = entity
            .components
            .values()
            .find_map(|comp| match comp {
                ComponentIr::Collider { half_extents, .. }
                | ComponentIr::Trigger { half_extents, .. } => Some(*half_extents),
                _ => None,
            })
            .unwrap_or_else(IrFixedVec3::one);

        let scale = entity.transform.scale;
        let hx = scaled_half_extent(base_half.x_bits, scale.x_bits);
        let hy = scaled_half_extent(base_half.y_bits, scale.y_bits);
        let hz = scaled_half_extent(base_half.z_bits, scale.z_bits);

        let p = entity.transform.position;
        Self {
            min: IrWorldVec3::from_bits(
                p.x_bits.saturating_sub(hx),
                p.y_bits.saturating_sub(hy),
                p.z_bits.saturating_sub(hz),
            ),
            max: IrWorldVec3::from_bits(
                p.x_bits.saturating_add(hx),
                p.y_bits.saturating_add(hy),
                p.z_bits.saturating_add(hz),
            ),
        }
    }

    /// Integer ray-vs-AABB slab intersection returning entry distance `t >= 0` in `I48F16` bits.
    ///
    /// Returns `None` if `ray.direction` is zero or the ray misses / points away from the box.
    pub fn intersect_ray(&self, ray: &IntRay) -> Option<i64> {
        let dir = ray.direction;
        if dir.x_bits == 0 && dir.y_bits == 0 && dir.z_bits == 0 {
            return None;
        }

        let mut t_min: i64 = 0;
        let mut t_max: i64 = i64::MAX;

        let axes = [
            (
                ray.origin.x_bits,
                i64::from(dir.x_bits),
                self.min.x_bits,
                self.max.x_bits,
            ),
            (
                ray.origin.y_bits,
                i64::from(dir.y_bits),
                self.min.y_bits,
                self.max.y_bits,
            ),
            (
                ray.origin.z_bits,
                i64::from(dir.z_bits),
                self.min.z_bits,
                self.max.z_bits,
            ),
        ];

        for (orig, d, bmin, bmax) in axes {
            if d == 0 {
                if orig < bmin || orig > bmax {
                    return None;
                }
                continue;
            }
            let delta_min = bmin.saturating_sub(orig);
            let delta_max = bmax.saturating_sub(orig);
            let t0 = fixed_div_i48f16(delta_min, d);
            let t1 = fixed_div_i48f16(delta_max, d);
            let (slab_near, slab_far) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
            if slab_near > t_min {
                t_min = slab_near;
            }
            if slab_far < t_max {
                t_max = slab_far;
            }
            if t_max < t_min {
                return None;
            }
        }

        Some(t_min)
    }
}

fn scaled_half_extent(base_bits: i32, scale_bits: i32) -> i64 {
    let base = i64::from(base_bits.saturating_abs());
    let scale = i64::from(scale_bits.saturating_abs());
    let product = base.saturating_mul(scale) >> 16;
    if product <= 0 {
        DEFAULT_PICK_HALF_EXTENT_BITS
    } else {
        product.min(MAX_LOCAL_COORD_BITS)
    }
}

/// Computes `(delta << 16) / dir` in pure `i64` without overflow or `i128`.
fn fixed_div_i48f16(delta: i64, dir: i64) -> i64 {
    debug_assert!(dir != 0);
    if delta == i64::MIN && dir == -1 {
        return i64::MAX;
    }
    // Split `delta = q * dir + r` so `(delta << 16) / dir = (q << 16) + ((r << 16) / dir)`.
    // Because `|r| < |dir| <= i32::MAX`, `r << 16` fits in `i64` with zero overflow.
    let q = delta / dir;
    let r = delta % dir;
    let q_shifted = q.saturating_mul(1_i64 << 16);
    let r_part = (r.saturating_mul(1_i64 << 16)) / dir;
    q_shifted.saturating_add(r_part)
}

/// Result of an integer raycast pick against [`SceneIr`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PickHit {
    pub entity_id: String,
    pub distance_bits: i64,
    pub hit_point: IrWorldVec3,
}

/// Pick the nearest enabled entity in `scene` intersected by `ray`.
///
/// Exact distance ties break deterministically by lexicographical `entity.id`.
pub fn raycast_pick_scene(scene: &SceneIr, ray: &IntRay) -> Option<PickHit> {
    let mut best: Option<(&str, i64)> = None;
    for entity in &scene.entities {
        if !entity.enabled {
            continue;
        }
        let aabb = IntAabb::from_entity(entity);
        if let Some(t) = aabb.intersect_ray(ray) {
            let is_better = match best {
                None => true,
                Some((best_id, best_t)) => {
                    t < best_t || (t == best_t && entity.id.as_str() < best_id)
                }
            };
            if is_better {
                best = Some((entity.id.as_str(), t));
            }
        }
    }

    best.map(|(id, t)| {
        let hit_point = IrWorldVec3::from_bits(
            ray.origin
                .x_bits
                .saturating_add(fixed_mul_t_dir(t, ray.direction.x_bits)),
            ray.origin
                .y_bits
                .saturating_add(fixed_mul_t_dir(t, ray.direction.y_bits)),
            ray.origin
                .z_bits
                .saturating_add(fixed_mul_t_dir(t, ray.direction.z_bits)),
        );
        PickHit {
            entity_id: id.to_string(),
            distance_bits: t,
            hit_point,
        }
    })
}

fn fixed_mul_t_dir(t: i64, dir_bits: i32) -> i64 {
    let d = i64::from(dir_bits);
    let hi = t >> 16;
    let lo = t & 0xFFFF;
    hi.saturating_mul(d)
        .saturating_add((lo.saturating_mul(d)) >> 16)
}

/// Active 3D gizmo manipulation mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GizmoMode {
    Translate,
    Rotate,
    Scale,
}

/// Active axis constraint for 3D gizmo drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GizmoAxis {
    X,
    Y,
    Z,
    Xy,
    Xz,
    Yz,
    All,
}

impl GizmoAxis {
    #[inline]
    pub const fn mask(self) -> (bool, bool, bool) {
        match self {
            Self::X => (true, false, false),
            Self::Y => (false, true, false),
            Self::Z => (false, false, true),
            Self::Xy => (true, true, false),
            Self::Xz => (true, false, true),
            Self::Yz => (false, true, true),
            Self::All => (true, true, true),
        }
    }
}

/// Fixed-point snapping parameters for 3D viewport gizmos.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GizmoSnapConfig {
    /// Grid increment in `I48F16` bits (`0` disables snapping).
    pub translate_grid_bits: i64,
    /// Rotation increment in `u32` BAM (`0` disables snapping).
    pub rotate_snap_bam: u32,
    /// Scale increment in `I16F16` bits (`0` disables snapping).
    pub scale_step_bits: i32,
}

impl Default for GizmoSnapConfig {
    fn default() -> Self {
        Self {
            translate_grid_bits: DEFAULT_TRANSLATE_SNAP_BITS,
            rotate_snap_bam: DEFAULT_ROTATE_SNAP_BAM,
            scale_step_bits: DEFAULT_SCALE_SNAP_BITS,
        }
    }
}

/// Input delta for a 3D gizmo drag gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GizmoDragInput {
    pub mode: GizmoMode,
    pub axis: GizmoAxis,
    /// Raw translation delta in `I48F16` bits (used when `mode == Translate`).
    pub delta_pos: IrWorldVec3,
    /// Raw signed yaw delta in BAM steps (used when `mode == Rotate`).
    pub delta_yaw_bam: i64,
    /// Raw scale delta in `I16F16` bits (used when `mode == Scale`).
    pub delta_scale: IrFixedVec3,
}

/// Quantize a `i64` coordinate to the nearest multiple of `step` (half-away-from-zero).
#[inline]
pub fn snap_i64(value: i64, step: i64) -> i64 {
    if step <= 1 {
        return value;
    }
    let half = step / 2;
    let adjusted = if value >= 0 {
        value.saturating_add(half)
    } else {
        value.saturating_sub(half)
    };
    (adjusted / step).saturating_mul(step)
}

/// Quantize an `i32` fixed-point value to the nearest multiple of `step`.
#[inline]
pub fn snap_i32(value: i32, step: i32) -> i32 {
    if step <= 1 {
        return value;
    }
    let snapped = snap_i64(i64::from(value), i64::from(step));
    i32::try_from(snapped.clamp(i64::from(i32::MIN), i64::from(i32::MAX))).unwrap_or(value)
}

/// Quantize a `u32` BAM angle to the nearest multiple of `step` modulo `2^32`.
#[inline]
pub fn snap_bam(angle: u32, step: u32) -> u32 {
    if step <= 1 {
        return angle;
    }
    let step64 = u64::from(step);
    let half = step64 / 2;
    let rounded = (u64::from(angle).saturating_add(half) / step64).saturating_mul(step64);
    // Low 32 bits wrap naturally modulo 2^32 (1 full turn).
    u32::try_from(rounded & 0xFFFF_FFFF).unwrap_or(0)
}

/// Apply a fixed-point-snapped 3D gizmo drag to `entity` and emit a canonical
/// [`EditorCommand::SetTransform`] clamped so both position and collider/trigger bounds stay
/// within `|coord| <= MAX_LOCAL_COORD_BITS`.
pub fn quantize_gizmo_drag(
    entity: &EntityIr,
    drag: &GizmoDragInput,
    snap: &GizmoSnapConfig,
) -> EditorCommand {
    let mut next: TransformIr = entity.transform;
    let (mx, my, mz) = drag.axis.mask();

    let mut max_hx = 0_i64;
    let mut max_hy = 0_i64;
    let mut max_hz = 0_i64;
    for comp in entity.components.values() {
        if let ComponentIr::Collider { half_extents, .. }
        | ComponentIr::Trigger { half_extents, .. } = comp
        {
            max_hx = max_hx.max(i64::from(half_extents.x_bits.saturating_abs()));
            max_hy = max_hy.max(i64::from(half_extents.y_bits.saturating_abs()));
            max_hz = max_hz.max(i64::from(half_extents.z_bits.saturating_abs()));
        }
    }
    let limit_x = MAX_LOCAL_COORD_BITS.saturating_sub(max_hx).max(0);
    let limit_y = MAX_LOCAL_COORD_BITS.saturating_sub(max_hy).max(0);
    let limit_z = MAX_LOCAL_COORD_BITS.saturating_sub(max_hz).max(0);

    match drag.mode {
        GizmoMode::Translate => {
            let step = snap.translate_grid_bits.max(0);
            if mx {
                let raw = next.position.x_bits.saturating_add(drag.delta_pos.x_bits);
                next.position.x_bits = snap_i64(raw, step).clamp(-limit_x, limit_x);
            }
            if my {
                let raw = next.position.y_bits.saturating_add(drag.delta_pos.y_bits);
                next.position.y_bits = snap_i64(raw, step).clamp(-limit_y, limit_y);
            }
            if mz {
                let raw = next.position.z_bits.saturating_add(drag.delta_pos.z_bits);
                next.position.z_bits = snap_i64(raw, step).clamp(-limit_z, limit_z);
            }
        }
        GizmoMode::Rotate => {
            let base = i64::from(next.yaw_bam);
            let shifted = base.wrapping_add(drag.delta_yaw_bam);
            let wrapped = u32::try_from(shifted.rem_euclid(1_i64 << 32)).unwrap_or(0);
            next.yaw_bam = snap_bam(wrapped, snap.rotate_snap_bam);
        }
        GizmoMode::Scale => {
            let step = snap.scale_step_bits.max(0);
            if mx {
                let raw = next.scale.x_bits.saturating_add(drag.delta_scale.x_bits);
                next.scale.x_bits =
                    snap_i32(raw, step).clamp(MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS);
            }
            if my {
                let raw = next.scale.y_bits.saturating_add(drag.delta_scale.y_bits);
                next.scale.y_bits =
                    snap_i32(raw, step).clamp(MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS);
            }
            if mz {
                let raw = next.scale.z_bits.saturating_add(drag.delta_scale.z_bits);
                next.scale.z_bits =
                    snap_i32(raw, step).clamp(MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS);
            }
        }
    }

    EditorCommand::SetTransform {
        id: entity.id.clone(),
        transform: next,
    }
}

/// Locked ADR-0001 viewport delivery path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewportPath {
    /// ADR-0001 locked primary path: `OwO Mux` Docked 120 Hz Metal Stage (`OWO_UI_STRICT_CSP` unmodified).
    DockedMetalStage,
    /// ADR-0001 retained standalone preview fallback: `WKWebView` / browser WebGPU canvas.
    WebGpuFallback,
}

/// Integer-quantized `OwO Mux` `ctl/watch_stage` (`StageRectHub`) snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StageRectSnapshot {
    pub seq: u64,
    pub x_px: i32,
    pub y_px: i32,
    pub width_px: u32,
    pub height_px: u32,
    /// HiDPI backing scale in milli-units (`2000` == `2.0x`).
    pub backing_scale_milli: u32,
    pub visible: bool,
    pub mux_frontmost: bool,
}

impl Default for StageRectSnapshot {
    fn default() -> Self {
        Self {
            seq: 0,
            x_px: 0,
            y_px: 0,
            width_px: 1280,
            height_px: 720,
            backing_scale_milli: 2_000,
            visible: true,
            mux_frontmost: true,
        }
    }
}

/// Integer microsecond frame pacing summary for 60 Hz / 120 Hz viewport telemetry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FramePacingStats {
    pub target_hz: u32,
    pub budget_us: u32,
    pub frames_recorded: u64,
    pub over_budget_frames: u64,
    pub last_frame_us: u32,
    pub max_frame_us: u32,
}

/// Deterministic ADR-0001 editor viewport state machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewportState {
    pub path: ViewportPath,
    pub stage_rect: StageRectSnapshot,
    pub pacing: FramePacingStats,
    pub active_gizmo_mode: GizmoMode,
    pub active_gizmo_axis: GizmoAxis,
    pub selected_entity_id: Option<String>,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self::new(ViewportPath::DockedMetalStage)
    }
}

impl ViewportState {
    /// Initialize viewport state for the requested ADR-0001 path.
    pub fn new(path: ViewportPath) -> Self {
        let (target_hz, budget_us) = match path {
            ViewportPath::DockedMetalStage => (120, FRAME_BUDGET_120HZ_US),
            ViewportPath::WebGpuFallback => (60, FRAME_BUDGET_60HZ_US),
        };
        Self {
            path,
            stage_rect: StageRectSnapshot::default(),
            pacing: FramePacingStats {
                target_hz,
                budget_us,
                frames_recorded: 0,
                over_budget_frames: 0,
                last_frame_us: 0,
                max_frame_us: 0,
            },
            active_gizmo_mode: GizmoMode::Translate,
            active_gizmo_axis: GizmoAxis::Xz,
            selected_entity_id: None,
        }
    }

    /// Apply a `watch_stage` snapshot; non-monotonic sequences (`seq == 0` or `seq <= current`) are ignored.
    /// Returns `true` if the snapshot was accepted and applied.
    pub fn apply_stage_rect(&mut self, mut snap: StageRectSnapshot) -> bool {
        if snap.seq == 0 || snap.seq <= self.stage_rect.seq {
            return false;
        }
        snap.width_px = snap.width_px.clamp(1, MAX_VIEWPORT_DIM_PX);
        snap.height_px = snap.height_px.clamp(1, MAX_VIEWPORT_DIM_PX);
        snap.backing_scale_milli = snap
            .backing_scale_milli
            .clamp(MIN_BACKING_SCALE_MILLI, MAX_BACKING_SCALE_MILLI);
        self.stage_rect = snap;
        true
    }

    /// Physical drawable dimensions `(width, height)` in pixels.
    #[inline]
    pub fn physical_drawable_size(&self) -> (u32, u32) {
        let w = (u64::from(self.stage_rect.width_px)
            * u64::from(self.stage_rect.backing_scale_milli))
            / 1_000;
        let h = (u64::from(self.stage_rect.height_px)
            * u64::from(self.stage_rect.backing_scale_milli))
            / 1_000;
        (
            u32::try_from(w).unwrap_or(u32::MAX),
            u32::try_from(h).unwrap_or(u32::MAX),
        )
    }

    /// Record a rendered frame duration in integer microseconds.
    pub fn record_frame_us(&mut self, frame_us: u32) {
        self.pacing.frames_recorded = self.pacing.frames_recorded.saturating_add(1);
        self.pacing.last_frame_us = frame_us;
        if frame_us > self.pacing.max_frame_us {
            self.pacing.max_frame_us = frame_us;
        }
        if frame_us > self.pacing.budget_us {
            self.pacing.over_budget_frames = self.pacing.over_budget_frames.saturating_add(1);
        }
    }

    /// Whether `OWO_UI_STRICT_CSP` remains completely unmodified (true for ADR-0001 Path B).
    #[inline]
    pub const fn strict_csp_unmodified(&self) -> bool {
        matches!(self.path, ViewportPath::DockedMetalStage)
    }
}
