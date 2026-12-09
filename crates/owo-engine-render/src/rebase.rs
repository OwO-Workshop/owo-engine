//! Camera-relative `I48F16` (`WorldVec3`) rebasing and pure `f32` matrix helpers.
//!
//! All world-space positions remain in `I48F16` (`i64`) inside the simulation.
//! Right at the `SIM -> GPU` firewall, we subtract `camera_pos` in exact `i64`
//! fixed-point before converting to camera-relative `f32`, eliminating vertex jitter
//! at large world coordinates (`±16,000 m` and beyond).

use owo_engine_math::{FxQuat, WorldVec3};
use owo_engine_sim::VisualCamera;

/// Reciprocal of `2^16` (`I48F16` / `I16F16` fractional unit) in `f64`.
pub const FIXED_16_SCALE_F64: f64 = 1.0 / 65_536.0;
/// Reciprocal of `2^30` (`I2F30` unit fixed-point fractional unit) in `f64`.
const UNIT_FIXED_SCALE_F64: f64 = 1.0 / 1_073_741_824.0;
/// Default vertical FOV (60 degrees in radians).
pub const DEFAULT_FOV_Y_RAD: f32 = core::f32::consts::FRAC_PI_3;
/// Default near clip plane (meters).
pub const DEFAULT_NEAR_PLANE: f32 = 0.1;
/// Default far clip plane (meters).
pub const DEFAULT_FAR_PLANE: f32 = 2_000.0;

/// Immutable camera snapshot crossing the `SIM -> GPU` firewall.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraState {
    /// Camera world-space origin in `I48F16`.
    pub world_pos: WorldVec3,
    /// Camera orientation quaternion (world-to-camera is its inverse).
    pub rotation: FxQuat,
    /// Vertical field of view in radians (clamped to `(0.05, PI - 0.05)`).
    pub fov_y_rad: f32,
    /// Near plane distance (`> 0.001`).
    pub near: f32,
    /// Far plane distance (`> near`).
    pub far: f32,
    /// Viewport dimensions `[width, height]` in pixels.
    pub viewport: [u32; 2],
}

impl CameraState {
    /// Create a camera at `world_pos` with `rotation` and default perspective parameters.
    #[inline]
    pub const fn new(world_pos: WorldVec3, rotation: FxQuat, viewport: [u32; 2]) -> Self {
        Self {
            world_pos,
            rotation,
            fov_y_rad: DEFAULT_FOV_Y_RAD,
            near: DEFAULT_NEAR_PLANE,
            far: DEFAULT_FAR_PLANE,
            viewport,
        }
    }

    /// Derive a render-side camera from a `VisualCamera` orbiting/following `target_pos`.
    pub fn from_visual_camera(
        visual: &VisualCamera,
        target_pos: WorldVec3,
        viewport: [u32; 2],
    ) -> Self {
        let yaw_q = FxQuat::from_axis_angle(owo_engine_math::UnitVec3::Y, visual.orbit_yaw);
        let pitch_q = FxQuat::from_axis_angle(owo_engine_math::UnitVec3::X, visual.orbit_pitch);
        let rotation = yaw_q.mul(pitch_q).normalized();

        // Place camera behind target along its local +Z axis by zoom_distance, plus follow_offset.
        let zoom_f = visual.zoom_distance().to_bits() as f64 * FIXED_16_SCALE_F64;
        let rot_m = quat_to_mat3_f32(rotation);
        // Column 2 of rotation matrix is local +Z (back direction in right-handed coords).
        let back = [rot_m[2][0] as f64, rot_m[2][1] as f64, rot_m[2][2] as f64];
        let offset_bits = [
            (back[0] * zoom_f * 65_536.0).round() as i64,
            (back[1] * zoom_f * 65_536.0).round() as i64,
            (back[2] * zoom_f * 65_536.0).round() as i64,
        ];
        let cam_pos = WorldVec3::new(
            target_pos
                .x
                .saturating_add_fixed(visual.follow_offset.x)
                .saturating_add(owo_engine_math::WorldCoord::from_bits(offset_bits[0])),
            target_pos
                .y
                .saturating_add_fixed(visual.follow_offset.y)
                .saturating_add(owo_engine_math::WorldCoord::from_bits(offset_bits[1])),
            target_pos
                .z
                .saturating_add_fixed(visual.follow_offset.z)
                .saturating_add(owo_engine_math::WorldCoord::from_bits(offset_bits[2])),
        );
        Self::new(cam_pos, rotation, viewport)
    }

    /// Safe aspect ratio (`width / height`), returning `1.0` for zero-sized viewports.
    #[inline]
    pub fn aspect(&self) -> f32 {
        if self.viewport[0] == 0 || self.viewport[1] == 0 {
            1.0
        } else {
            self.viewport[0] as f32 / self.viewport[1] as f32
        }
    }

    /// Sanitized `(fov_y, near, far)` preventing NaN/Inf projection matrices under fuzzing.
    #[inline]
    pub fn sanitized_clip_params(&self) -> (f32, f32, f32) {
        let fov = if self.fov_y_rad.is_finite() {
            self.fov_y_rad.clamp(0.05, core::f32::consts::PI - 0.05)
        } else {
            DEFAULT_FOV_Y_RAD
        };
        let near = if self.near.is_finite() && self.near > 0.001 {
            self.near.min(100.0)
        } else {
            DEFAULT_NEAR_PLANE
        };
        let far = if self.far.is_finite() && self.far > near + 0.1 {
            self.far.min(100_000.0)
        } else {
            (near + 100.0).max(DEFAULT_FAR_PLANE)
        };
        (fov, near, far)
    }
}

/// Camera-relative view, projection, and combined view-projection matrices (column-major).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraMatrices {
    pub view: [[f32; 4]; 4],
    pub proj: [[f32; 4]; 4],
    pub view_proj: [[f32; 4]; 4],
}

/// Rebase an `I48F16` [`WorldVec3`] into camera-relative `[f32; 3]` meters.
///
/// Subtraction is performed in exact `i64` (`I48F16`) before converting to float, so
/// translating both camera and object by `±16,000 m` (or `±10^9 m`) produces
/// bit-identical `[f32; 3]` coordinates with zero jitter.
#[inline]
pub fn rebase_world_to_camera_f32(world_pos: WorldVec3, camera_pos: WorldVec3) -> [f32; 3] {
    let dx = world_pos.x.to_bits().saturating_sub(camera_pos.x.to_bits());
    let dy = world_pos.y.to_bits().saturating_sub(camera_pos.y.to_bits());
    let dz = world_pos.z.to_bits().saturating_sub(camera_pos.z.to_bits());
    [
        (dx as f64 * FIXED_16_SCALE_F64) as f32,
        (dy as f64 * FIXED_16_SCALE_F64) as f32,
        (dz as f64 * FIXED_16_SCALE_F64) as f32,
    ]
}

/// Convert a deterministic [`FxQuat`] (`I2F30`) to a normalized `f32` `[x, y, z, w]` quaternion.
#[inline]
pub fn fx_quat_to_f32(q: FxQuat) -> [f32; 4] {
    let x = (q.x().to_bits() as f64 * UNIT_FIXED_SCALE_F64) as f32;
    let y = (q.y().to_bits() as f64 * UNIT_FIXED_SCALE_F64) as f32;
    let z = (q.z().to_bits() as f64 * UNIT_FIXED_SCALE_F64) as f32;
    let w = (q.w().to_bits() as f64 * UNIT_FIXED_SCALE_F64) as f32;
    let len_sq = x * x + y * y + z * z + w * w;
    if len_sq > 1e-12 && len_sq.is_finite() {
        let inv = len_sq.sqrt().recip();
        [x * inv, y * inv, z * inv, w * inv]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// Convert [`FxQuat`] to a column-major 3x3 rotation matrix (`[col0, col1, col2]`).
#[inline]
pub fn quat_to_mat3_f32(q: FxQuat) -> [[f32; 3]; 3] {
    let [x, y, z, w] = fx_quat_to_f32(q);
    let x2 = x + x;
    let y2 = y + y;
    let z2 = z + z;
    let xx = x * x2;
    let xy = x * y2;
    let xz = x * z2;
    let yy = y * y2;
    let yz = y * z2;
    let zz = z * z2;
    let wx = w * x2;
    let wy = w * y2;
    let wz = w * z2;
    [
        [1.0 - (yy + zz), xy + wz, xz - wy],
        [xy - wz, 1.0 - (xx + zz), yz + wx],
        [xz + wy, yz - wx, 1.0 - (xx + yy)],
    ]
}

/// Build a camera-relative view matrix (camera sits at `(0, 0, 0)`).
pub fn camera_relative_view_matrix(rotation: FxQuat) -> [[f32; 4]; 4] {
    // View matrix is the transpose (inverse) of the camera's rotation matrix, with zero translation.
    let r = quat_to_mat3_f32(rotation);
    [
        [r[0][0], r[1][0], r[2][0], 0.0],
        [r[0][1], r[1][1], r[2][1], 0.0],
        [r[0][2], r[1][2], r[2][2], 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// Right-handed perspective projection matrix for `wgpu` clip space (`z in [0, 1]`).
pub fn mat4_perspective_rh(fov_y_rad: f32, aspect: f32, near: f32, far: f32) -> [[f32; 4]; 4] {
    let f = (fov_y_rad * 0.5).tan().recip();
    let inv_range = 1.0 / (near - far);
    [
        [f / aspect, 0.0, 0.0, 0.0],
        [0.0, f, 0.0, 0.0],
        [0.0, 0.0, far * inv_range, -1.0],
        [0.0, 0.0, (near * far) * inv_range, 0.0],
    ]
}

/// Right-handed orthographic projection matrix for `wgpu` clip space (`z in [0, 1]`).
pub fn mat4_ortho_rh(
    left: f32,
    right: f32,
    bottom: f32,
    top: f32,
    near: f32,
    far: f32,
) -> [[f32; 4]; 4] {
    let rml = 1.0 / (right - left);
    let tmb = 1.0 / (top - bottom);
    let nmf = 1.0 / (near - far);
    [
        [2.0 * rml, 0.0, 0.0, 0.0],
        [0.0, 2.0 * tmb, 0.0, 0.0],
        [0.0, 0.0, nmf, 0.0],
        [
            -(right + left) * rml,
            -(top + bottom) * tmb,
            near * nmf,
            1.0,
        ],
    ]
}

/// Compute camera-relative [`CameraMatrices`] for the given [`CameraState`].
pub fn compute_camera_matrices(camera: &CameraState) -> CameraMatrices {
    let (fov, near, far) = camera.sanitized_clip_params();
    let view = camera_relative_view_matrix(camera.rotation);
    let proj = mat4_perspective_rh(fov, camera.aspect(), near, far);
    let view_proj = mat4_mul(proj, view);
    CameraMatrices {
        view,
        proj,
        view_proj,
    }
}

/// Build a camera-relative 4x4 column-major model matrix for an instance.
pub fn model_matrix_camera_relative(
    world_pos: WorldVec3,
    rotation: FxQuat,
    scale: [f32; 3],
    camera_pos: WorldVec3,
) -> [[f32; 4]; 4] {
    let t = rebase_world_to_camera_f32(world_pos, camera_pos);
    let r = quat_to_mat3_f32(rotation);
    let sx = if scale[0].is_finite() { scale[0] } else { 1.0 };
    let sy = if scale[1].is_finite() { scale[1] } else { 1.0 };
    let sz = if scale[2].is_finite() { scale[2] } else { 1.0 };
    [
        [r[0][0] * sx, r[0][1] * sx, r[0][2] * sx, 0.0],
        [r[1][0] * sy, r[1][1] * sy, r[1][2] * sy, 0.0],
        [r[2][0] * sz, r[2][1] * sz, r[2][2] * sz, 0.0],
        [t[0], t[1], t[2], 1.0],
    ]
}

/// Column-major 4x4 matrix multiplication `a * b`.
#[inline]
pub fn mat4_mul(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut out = [[0.0f32; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] =
                a[0][r] * b[c][0] + a[1][r] * b[c][1] + a[2][r] * b[c][2] + a[3][r] * b[c][3];
        }
    }
    out
}

/// Transform a 3D point `(x, y, z, 1)` by a column-major 4x4 matrix.
#[inline]
pub fn mat4_mul_point(m: [[f32; 4]; 4], p: [f32; 3]) -> [f32; 4] {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
        m[0][3] * p[0] + m[1][3] * p[1] + m[2][3] * p[2] + m[3][3],
    ]
}
