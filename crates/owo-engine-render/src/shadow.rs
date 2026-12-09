//! Texel-snapped directional shadow map projection in camera-relative coordinates.
//!
//! Snapping the orthographic shadow frustum origin to integer multiples of the
//! shadow texel size in light space prevents shadow swimming/shimmering as the
//! camera translates across large `I48F16` worlds.

use owo_engine_math::WorldVec3;

use crate::rebase::{FIXED_16_SCALE_F64, mat4_mul, mat4_ortho_rh};

/// Default directional shadow map resolution (`1024 x 1024` `Depth32Float`).
pub const DEFAULT_SHADOW_MAP_SIZE: u32 = 1024;

/// Directional sun light and orthographic shadow frustum parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionalLight {
    /// Direction *toward* the scene (normalized internally; e.g. `[-0.4, -0.8, -0.4]`).
    pub direction: [f32; 3],
    /// Linear RGB light color.
    pub color: [f32; 3],
    /// Directional intensity multiplier.
    pub intensity: f32,
    /// Ambient light floor (`[0.0, 1.0]`).
    pub ambient: f32,
    /// Half-extent (meters) of the square orthographic shadow box around the camera.
    pub shadow_half_extent: f32,
    /// Total depth range (meters) along the light axis.
    pub shadow_depth: f32,
    /// Constant depth bias for shadow comparison.
    pub shadow_bias: f32,
}

impl Default for DirectionalLight {
    fn default() -> Self {
        Self {
            direction: [-0.4, -0.85, -0.35],
            color: [1.0, 0.97, 0.92],
            intensity: 1.0,
            ambient: 0.28,
            shadow_half_extent: 48.0,
            shadow_depth: 160.0,
            shadow_bias: 0.0025,
        }
    }
}

impl DirectionalLight {
    /// Return a sanitized unit direction vector (never zero or NaN).
    #[inline]
    pub fn normalized_direction(&self) -> [f32; 3] {
        let [x, y, z] = self.direction;
        let len_sq = x * x + y * y + z * z;
        if len_sq > 1e-8 && len_sq.is_finite() {
            let inv = len_sq.sqrt().recip();
            [x * inv, y * inv, z * inv]
        } else {
            let inv = (0.4f32 * 0.4 + 0.85 * 0.85 + 0.35 * 0.35).sqrt().recip();
            [-0.4 * inv, -0.85 * inv, -0.35 * inv]
        }
    }
}

/// Output of texel-snapped directional shadow calculation in camera-relative space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowProjection {
    /// Camera-relative light view-projection matrix (`z in [0, 1]`).
    pub light_view_proj: [[f32; 4]; 4],
    /// World units per shadow map texel (`2 * half_extent / shadow_map_size`).
    pub texel_world_size: f32,
    /// Sub-texel camera-relative offset applied along `(light_right, light_up)` to lock texels.
    pub snap_offset_uv: [f32; 2],
}

/// Compute a texel-snapped orthographic directional shadow view-projection matrix
/// expressed in **camera-relative** coordinates (so shaders multiply by the same
/// camera-relative model matrix).
pub fn compute_texel_snapped_light_vp(
    light: &DirectionalLight,
    camera_pos: WorldVec3,
    shadow_map_size: u32,
) -> ShadowProjection {
    let dir = light.normalized_direction();
    let size = shadow_map_size.max(64);
    let half_extent = if light.shadow_half_extent.is_finite() && light.shadow_half_extent > 1.0 {
        light.shadow_half_extent.clamp(1.0, 2_048.0)
    } else {
        48.0
    };
    let depth = if light.shadow_depth.is_finite() && light.shadow_depth > 4.0 {
        light.shadow_depth.clamp(4.0, 4_096.0)
    } else {
        160.0
    };

    // Orthonormal light basis `(right, up, back)` where light looks along `dir = -back`.
    let back = [-dir[0], -dir[1], -dir[2]];
    let ref_up = if back[1].abs() > 0.95 {
        [0.0f32, 0.0, 1.0]
    } else {
        [0.0f32, 1.0, 0.0]
    };
    let right = normalize3(cross3(ref_up, back));
    let up = cross3(back, right);

    // Project camera world position (in f64 from exact I48F16) onto `(right, up)` and snap to texels.
    let texel_size_f64 = (2.0 * f64::from(half_extent)) / f64::from(size);
    let cx = camera_pos.x.to_bits() as f64 * FIXED_16_SCALE_F64;
    let cy = camera_pos.y.to_bits() as f64 * FIXED_16_SCALE_F64;
    let cz = camera_pos.z.to_bits() as f64 * FIXED_16_SCALE_F64;

    let cam_u = cx * f64::from(right[0]) + cy * f64::from(right[1]) + cz * f64::from(right[2]);
    let cam_v = cx * f64::from(up[0]) + cy * f64::from(up[1]) + cz * f64::from(up[2]);

    // Fractional sub-texel remainder in `[-0.5 * texel, 0.5 * texel]` stays bounded even at ±16 km.
    let snap_u = ((cam_u / texel_size_f64).round() * texel_size_f64 - cam_u) as f32;
    let snap_v = ((cam_v / texel_size_f64).round() * texel_size_f64 - cam_v) as f32;

    // Camera-relative light view matrix: rotates camera-relative points into light space,
    // shifted by `(snap_u, snap_v)` so the shadow texel grid is locked in world space,
    // and offset back by `depth * 0.5` along `back` so casters behind the camera still cast shadows.
    let half_depth = depth * 0.5;
    let light_view: [[f32; 4]; 4] = [
        [right[0], up[0], back[0], 0.0],
        [right[1], up[1], back[1], 0.0],
        [right[2], up[2], back[2], 0.0],
        [-snap_u, -snap_v, -half_depth, 1.0],
    ];
    let light_proj = mat4_ortho_rh(
        -half_extent,
        half_extent,
        -half_extent,
        half_extent,
        0.0,
        depth,
    );
    let light_view_proj = mat4_mul(light_proj, light_view);

    ShadowProjection {
        light_view_proj,
        texel_world_size: texel_size_f64 as f32,
        snap_offset_uv: [snap_u, snap_v],
    }
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if len_sq > 1e-12 {
        let inv = len_sq.sqrt().recip();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        [1.0, 0.0, 0.0]
    }
}
