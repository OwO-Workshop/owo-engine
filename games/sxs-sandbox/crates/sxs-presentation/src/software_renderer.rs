//! Real-time 3D chase-camera PS1/N64 software rasterizer for the playable browser SxS build.
//!
//! Strictly presentation-only and 100% safe Rust: reads committed `SxsSandboxWorld`,
//! `SxsArticulation`, `biome_terrain_height`, `MODULAR_KIT_CATALOG`, and checkpoints to
//! render a crisp `320x180` RGBA8888 framebuffer into linear WASM memory.

use owo_engine_math::{FxQuat, WorldVec3};
use sxs_sandbox::{
    ArmKind, BIOME_ZONES, BiomeId, MODULAR_KIT_CATALOG, PartTransform, SandboxCheckpoint,
    SxsArticulation, biome_at_z, biome_terrain_height,
};

use crate::fixed_to_f32;

// shortcut: CPU 320x180 Canvas 2D blit used for both WebGPU and WebGL2 bundles, upgrade to native wgpu surface presentation when wired
/// Framebuffer width in pixels (crisp PS1/N64 16:9 widescreen).
pub const FB_WIDTH: usize = 320;
/// Framebuffer height in pixels (crisp PS1/N64 16:9 widescreen).
pub const FB_HEIGHT: usize = 180;
/// Framebuffer byte length (`320 * 180 * 4` RGBA8888).
pub const FB_BYTE_LEN: usize = FB_WIDTH * FB_HEIGHT * 4;

const NEAR_PLANE: f32 = 0.35;
const FAR_PLANE: f32 = 105.0;
const FOV_Y_SCALE: f32 = 1.45;

#[derive(Clone, Copy, Debug)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

impl Vec3 {
    #[inline]
    const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }

    #[inline]
    fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[inline]
    fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[inline]
    fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    #[inline]
    fn normalize(self) -> Self {
        let len_sq = self.dot(self);
        if len_sq <= 1e-10 {
            Self::new(0.0, 0.0, 1.0)
        } else {
            self.scale(1.0 / len_sq.sqrt())
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CameraBasis {
    eye: Vec3,
    right: Vec3,
    up: Vec3,
    forward: Vec3,
}

/// Presentation-side smoothed chase camera (never feeds back into sim).
#[derive(Clone, Copy, Debug)]
struct ChaseCamera {
    eye: Vec3,
    target: Vec3,
    initialized: bool,
}

impl ChaseCamera {
    const fn new() -> Self {
        Self {
            eye: Vec3::new(0.0, 4.0, -7.5),
            target: Vec3::new(0.0, 1.2, 4.0),
            initialized: false,
        }
    }

    fn reset(&mut self) {
        self.initialized = false;
    }

    fn update(&mut self, chassis_pos: Vec3, chassis_rot: FxQuat) -> CameraBasis {
        let fwd_raw = rotate_vec3(chassis_rot, Vec3::new(0.0, 0.0, 1.0));
        // Keep chase camera horizon-leveled on yaw so bumpy terrain feels punchy without nausea.
        let horiz = Vec3::new(fwd_raw.x, 0.0, fwd_raw.z);
        let fwd = if horiz.dot(horiz) > 1e-4 {
            horiz.normalize()
        } else {
            Vec3::new(0.0, 0.0, 1.0)
        };

        let desired_eye = Vec3::new(
            chassis_pos.x - fwd.x * 7.4,
            chassis_pos.y + 3.25,
            chassis_pos.z - fwd.z * 7.4,
        );
        let desired_target = Vec3::new(
            chassis_pos.x + fwd.x * 5.0,
            chassis_pos.y + 1.05,
            chassis_pos.z + fwd.z * 5.0,
        );

        if !self.initialized {
            self.eye = desired_eye;
            self.target = desired_target;
            self.initialized = true;
        } else {
            let alpha = 0.16;
            self.eye = lerp_vec3(self.eye, desired_eye, alpha);
            self.target = lerp_vec3(self.target, desired_target, 0.28);
        }

        // Keep camera cleanly above local terrain height.
        let ground_y = sample_terrain_y(self.eye.x, self.eye.z) + 1.25;
        if self.eye.y < ground_y {
            self.eye.y = ground_y;
        }

        let forward = self.target.sub(self.eye).normalize();
        let world_up = Vec3::new(0.0, 1.0, 0.0);
        let right = world_up.cross(forward).normalize();
        let up = forward.cross(right).normalize();

        CameraBasis {
            eye: self.eye,
            right,
            up,
            forward,
        }
    }
}

/// CPU PS1/N64 software rasterizer owning a `320x180` RGBA8888 color buffer and `f32` Z-buffer.
pub struct SoftwareRenderer {
    rgba: Vec<u8>,
    depth: Vec<f32>,
    camera: ChaseCamera,
}

impl Default for SoftwareRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftwareRenderer {
    pub fn new() -> Self {
        Self {
            rgba: vec![0u8; FB_BYTE_LEN],
            depth: vec![FAR_PLANE; FB_WIDTH * FB_HEIGHT],
            camera: ChaseCamera::new(),
        }
    }

    pub fn reset_camera(&mut self) {
        self.camera.reset();
    }

    #[inline]
    pub fn rgba_bytes(&self) -> &[u8] {
        &self.rgba
    }

    #[inline]
    pub fn rgba_ptr(&self) -> *const u8 {
        self.rgba.as_ptr()
    }

    /// Render one complete 3D frame: sky, 4-biome terrain, modular props, checkpoints,
    /// articulated player SxS, and optional translucent ghost SxS.
    pub fn render_frame(
        &mut self,
        player: &SxsArticulation,
        ghost: Option<&SxsArticulation>,
        checkpoints: &[SandboxCheckpoint],
        active_checkpoint_idx: usize,
        active_biome: BiomeId,
    ) {
        let chassis_pos = world_to_vec3(player.chassis.world_pos);
        let cam = self.camera.update(chassis_pos, player.chassis.rotation);

        let (sky_top, sky_horizon, fog_rgb) = biome_sky_colors(active_biome);
        self.clear_sky_and_depth(sky_top, sky_horizon, cam.forward.y);

        // 1. Render 4-biome terrain grid centered around the SxS.
        self.draw_terrain(&cam, chassis_pos, fog_rgb);

        // 2. Render nearby modular kit props (ramps, ledges, gantries).
        self.draw_modular_props(&cam, chassis_pos, fog_rgb);

        // 3. Render checkpoint gates & active beacon.
        self.draw_checkpoints(&cam, checkpoints, active_checkpoint_idx, fog_rgb);

        // 4. Render ground shadow + articulated 13-part player SxS.
        self.draw_ground_shadow(&cam, chassis_pos, fog_rgb);
        self.draw_sxs(&cam, player, false, fog_rgb);

        // 5. Render translucent cobalt ghost racer if active.
        if let Some(ghost_art) = ghost {
            self.draw_sxs(&cam, ghost_art, true, fog_rgb);
        }
    }

    fn clear_sky_and_depth(&mut self, top: [u8; 3], horizon: [u8; 3], cam_pitch_y: f32) {
        self.depth.fill(FAR_PLANE);
        let horizon_row =
            ((0.46 + cam_pitch_y * 0.42) * (FB_HEIGHT as f32)).clamp(16.0, (FB_HEIGHT - 16) as f32);

        for y in 0..FB_HEIGHT {
            let yf = y as f32;
            let rgb = if yf <= horizon_row {
                let t = (yf / horizon_row).clamp(0.0, 1.0);
                lerp_rgb(top, horizon, t * t)
            } else {
                // Distant ground haze below horizon before terrain overwrites it.
                let t = ((yf - horizon_row) / (FB_HEIGHT as f32 - horizon_row)).clamp(0.0, 1.0);
                lerp_rgb(horizon, [38, 34, 30], t * 0.65)
            };
            let row_start = y * FB_WIDTH * 4;
            for x in 0..FB_WIDTH {
                let off = row_start + x * 4;
                self.rgba[off] = rgb[0];
                self.rgba[off + 1] = rgb[1];
                self.rgba[off + 2] = rgb[2];
                self.rgba[off + 3] = 255;
            }
        }
    }

    fn draw_terrain(&mut self, cam: &CameraBasis, center: Vec3, fog_rgb: [u8; 3]) {
        const CELL: i32 = 4;
        const HALF_X: i32 = 11; // 88 m wide
        const MIN_Z_OFF: i32 = -5; // 20 m behind
        const MAX_Z_OFF: i32 = 20; // 80 m ahead

        let base_gx = (center.x / CELL as f32).floor() as i32;
        let base_gz = (center.z / CELL as f32).floor() as i32;

        // Orient the terrain grid roughly along camera forward XZ so we maximize forward visibility.
        let fwd_x = cam.forward.x;
        let fwd_z = cam.forward.z;
        let step_forward_z = if fwd_z.abs() >= fwd_x.abs() {
            if fwd_z >= 0.0 {
                (MIN_Z_OFF, MAX_Z_OFF, -HALF_X, HALF_X)
            } else {
                (-MAX_Z_OFF, -MIN_Z_OFF, -HALF_X, HALF_X)
            }
        } else if fwd_x >= 0.0 {
            (-HALF_X, HALF_X, MIN_Z_OFF, MAX_Z_OFF)
        } else {
            (-HALF_X, HALF_X, -MAX_Z_OFF, -MIN_Z_OFF)
        };

        let (z0_off, z1_off, x0_off, x1_off) = step_forward_z;

        for gz in (base_gz + z0_off)..(base_gz + z1_off) {
            let wz0 = gz * CELL;
            let wz1 = (gz + 1) * CELL;
            let biome = biome_at_z(i64::from(wz0 + CELL / 2));

            for gx in (base_gx + x0_off)..(base_gx + x1_off) {
                let wx0 = gx * CELL;
                let wx1 = (gx + 1) * CELL;

                let y00 = sample_terrain_y(wx0 as f32, wz0 as f32);
                let y10 = sample_terrain_y(wx1 as f32, wz0 as f32);
                let y11 = sample_terrain_y(wx1 as f32, wz1 as f32);
                let y01 = sample_terrain_y(wx0 as f32, wz1 as f32);

                let v00 = Vec3::new(wx0 as f32, y00, wz0 as f32);
                let v10 = Vec3::new(wx1 as f32, y10, wz0 as f32);
                let v11 = Vec3::new(wx1 as f32, y11, wz1 as f32);
                let v01 = Vec3::new(wx0 as f32, y01, wz1 as f32);

                let checker = ((gx ^ gz) & 1) != 0;
                let is_corridor = wx0.abs() <= 24;
                let base_color = biome_ground_color(biome, checker, is_corridor);

                self.draw_world_tri(cam, v00, v01, v11, base_color, false, fog_rgb);
                self.draw_world_tri(cam, v00, v11, v10, base_color, false, fog_rgb);
            }
        }

        // Draw biome boundary markers on the corridor edges so biome transitions pop visually.
        for zone in BIOME_ZONES {
            let bz = zone.min_z as f32;
            if (bz - center.z).abs() > 75.0 {
                continue;
            }
            for &side_x in &[-22.0_f32, 22.0_f32] {
                let by = sample_terrain_y(side_x, bz);
                self.draw_axis_box(
                    cam,
                    Vec3::new(side_x, by + 2.0, bz),
                    [0.5, 2.0, 0.5],
                    [245, 220, 90],
                    false,
                    fog_rgb,
                );
            }
        }
    }

    fn draw_modular_props(&mut self, cam: &CameraBasis, center: Vec3, fog_rgb: [u8; 3]) {
        for piece in MODULAR_KIT_CATALOG {
            let px = piece.anchor_m[0] as f32;
            let pz = piece.anchor_m[2] as f32;
            let dx = px - center.x;
            let dz = pz - center.z;
            if dx * dx + dz * dz > 80.0 * 80.0 {
                continue;
            }
            let hx = (piece.half_extents_dm[0] as f32) * 0.1;
            let hy = (piece.half_extents_dm[1] as f32) * 0.1;
            let hz = (piece.half_extents_dm[2] as f32) * 0.1;
            let py = sample_terrain_y(px, pz) + hy * 0.5;
            let color = match piece.biome {
                BiomeId::RedRockCanyon => [186, 86, 54],
                BiomeId::DesertDunes => [222, 182, 108],
                BiomeId::AlpineMudForest => [102, 78, 52],
                BiomeId::GlacierRidge => [182, 218, 240],
            };
            self.draw_axis_box(
                cam,
                Vec3::new(px, py, pz),
                [hx, hy, hz],
                color,
                false,
                fog_rgb,
            );
        }
    }

    fn draw_checkpoints(
        &mut self,
        cam: &CameraBasis,
        checkpoints: &[SandboxCheckpoint],
        active_idx: usize,
        fog_rgb: [u8; 3],
    ) {
        if checkpoints.is_empty() {
            return;
        }
        let active = active_idx % checkpoints.len();
        for (idx, cp) in checkpoints.iter().enumerate() {
            let cx = cp.x_m as f32;
            let cz = cp.z_m as f32;
            let dx = cx - cam.eye.x;
            let dz = cz - cam.eye.z;
            if dx * dx + dz * dz > FAR_PLANE * FAR_PLANE {
                continue;
            }
            let is_active = idx == active;
            let pillar_color = if is_active {
                [255, 208, 42]
            } else {
                [110, 210, 235]
            };
            let bar_color = if is_active {
                [255, 92, 42]
            } else {
                [76, 156, 198]
            };
            let half_gate = (cp.radius_m as f32 * 0.35).clamp(4.0, 7.5);
            let left_y = sample_terrain_y(cx - half_gate, cz);
            let right_y = sample_terrain_y(cx + half_gate, cz);
            let top_y = left_y.max(right_y) + 6.5;

            self.draw_axis_box(
                cam,
                Vec3::new(cx - half_gate, left_y + 3.25, cz),
                [0.45, 3.25, 0.45],
                pillar_color,
                false,
                fog_rgb,
            );
            self.draw_axis_box(
                cam,
                Vec3::new(cx + half_gate, right_y + 3.25, cz),
                [0.45, 3.25, 0.45],
                pillar_color,
                false,
                fog_rgb,
            );
            self.draw_axis_box(
                cam,
                Vec3::new(cx, top_y, cz),
                [half_gate + 0.5, 0.45, 0.45],
                bar_color,
                false,
                fog_rgb,
            );
            if is_active {
                // Tall translucent beacon spire above the active checkpoint.
                self.draw_axis_box(
                    cam,
                    Vec3::new(cx, top_y + 8.0, cz),
                    [0.35, 8.0, 0.35],
                    [255, 232, 92],
                    true,
                    fog_rgb,
                );
            }
        }
    }

    fn draw_ground_shadow(&mut self, cam: &CameraBasis, chassis_pos: Vec3, fog_rgb: [u8; 3]) {
        let gy = sample_terrain_y(chassis_pos.x, chassis_pos.z) + 0.06;
        let sx = 1.25;
        let sz = 1.85;
        let v0 = Vec3::new(chassis_pos.x - sx, gy, chassis_pos.z - sz);
        let v1 = Vec3::new(chassis_pos.x + sx, gy, chassis_pos.z - sz);
        let v2 = Vec3::new(chassis_pos.x + sx, gy, chassis_pos.z + sz);
        let v3 = Vec3::new(chassis_pos.x - sx, gy, chassis_pos.z + sz);
        self.draw_world_tri(cam, v0, v2, v1, [16, 16, 20], true, fog_rgb);
        self.draw_world_tri(cam, v0, v3, v2, [16, 16, 20], true, fog_rgb);
    }

    fn draw_sxs(
        &mut self,
        cam: &CameraBasis,
        art: &SxsArticulation,
        is_ghost: bool,
        fog_rgb: [u8; 3],
    ) {
        let (chassis_col, cage_col, arm_col, trail_col, coil_col, wheel_col, hub_col) = if is_ghost
        {
            (
                [64, 182, 255],
                [120, 224, 255],
                [48, 148, 230],
                [48, 148, 230],
                [150, 238, 255],
                [42, 128, 210],
                [160, 235, 255],
            )
        } else {
            (
                [238, 88, 36],   // vibrant OwO rally orange chassis
                [42, 46, 54],    // dark tubular roll-cage roof
                [226, 186, 52],  // gold front A-arms
                [142, 152, 168], // machined steel rear trailing arms
                [255, 64, 52],   // red coilover shocks
                [36, 38, 42],    // knobby rubber tire
                [214, 218, 224], // alloy wheel hub
            )
        };

        // Main chassis tub.
        self.draw_part_box(
            cam,
            &art.chassis,
            [0.86, 0.34, 1.52],
            [0.0, 0.0, 0.0],
            chassis_col,
            is_ghost,
            fog_rgb,
        );
        // Roll-cage upper cabin box.
        self.draw_part_box(
            cam,
            &art.chassis,
            [0.72, 0.34, 0.78],
            [0.0, 0.52, -0.10],
            cage_col,
            is_ghost,
            fog_rgb,
        );

        // Articulated corners: arms, coilovers, and spinning/steered wheels.
        for corner in &art.corners {
            match corner.arm_kind {
                ArmKind::FrontAArm => {
                    self.draw_part_box(
                        cam,
                        &corner.arm,
                        [0.46, 0.06, 0.13],
                        [0.0, 0.0, 0.0],
                        arm_col,
                        is_ghost,
                        fog_rgb,
                    );
                }
                ArmKind::RearTrailingArm => {
                    self.draw_part_box(
                        cam,
                        &corner.arm,
                        [0.09, 0.08, 0.48],
                        [0.0, 0.0, 0.0],
                        trail_col,
                        is_ghost,
                        fog_rgb,
                    );
                }
            }
            self.draw_part_box(
                cam,
                &corner.coilover,
                [0.07, 0.44, 0.07],
                [0.0, 0.0, 0.0],
                coil_col,
                is_ghost,
                fog_rgb,
            );
            // Tire outer body + contrasting hub spoke bar so wheel spin is clearly visible.
            self.draw_part_box(
                cam,
                &corner.wheel,
                [0.17, 0.39, 0.39],
                [0.0, 0.0, 0.0],
                wheel_col,
                is_ghost,
                fog_rgb,
            );
            self.draw_part_box(
                cam,
                &corner.wheel,
                [0.19, 0.12, 0.24],
                [0.0, 0.0, 0.0],
                hub_col,
                is_ghost,
                fog_rgb,
            );
        }
    }

    fn draw_axis_box(
        &mut self,
        cam: &CameraBasis,
        center: Vec3,
        half: [f32; 3],
        color: [u8; 3],
        translucent: bool,
        fog_rgb: [u8; 3],
    ) {
        let [hx, hy, hz] = half;
        let corners = [
            Vec3::new(center.x - hx, center.y - hy, center.z - hz),
            Vec3::new(center.x + hx, center.y - hy, center.z - hz),
            Vec3::new(center.x + hx, center.y + hy, center.z - hz),
            Vec3::new(center.x - hx, center.y + hy, center.z - hz),
            Vec3::new(center.x - hx, center.y - hy, center.z + hz),
            Vec3::new(center.x + hx, center.y - hy, center.z + hz),
            Vec3::new(center.x + hx, center.y + hy, center.z + hz),
            Vec3::new(center.x - hx, center.y + hy, center.z + hz),
        ];
        self.draw_box_corners(cam, &corners, color, translucent, fog_rgb);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_part_box(
        &mut self,
        cam: &CameraBasis,
        part: &PartTransform,
        half: [f32; 3],
        local_offset: [f32; 3],
        color: [u8; 3],
        translucent: bool,
        fog_rgb: [u8; 3],
    ) {
        let sx = fixed_to_f32(part.scale.x).clamp(0.15, 2.5);
        let sy = fixed_to_f32(part.scale.y).clamp(0.15, 2.5);
        let sz = fixed_to_f32(part.scale.z).clamp(0.15, 2.5);
        let hx = half[0] * sx;
        let hy = half[1] * sy;
        let hz = half[2] * sz;
        let [ox, oy, oz] = local_offset;
        let origin = world_to_vec3(part.world_pos);
        let local = [
            Vec3::new(ox - hx, oy - hy, oz - hz),
            Vec3::new(ox + hx, oy - hy, oz - hz),
            Vec3::new(ox + hx, oy + hy, oz - hz),
            Vec3::new(ox - hx, oy + hy, oz - hz),
            Vec3::new(ox - hx, oy - hy, oz + hz),
            Vec3::new(ox + hx, oy - hy, oz + hz),
            Vec3::new(ox + hx, oy + hy, oz + hz),
            Vec3::new(ox - hx, oy + hy, oz + hz),
        ];
        let corners = local.map(|v| origin.add(rotate_vec3(part.rotation, v)));
        self.draw_box_corners(cam, &corners, color, translucent, fog_rgb);
    }

    fn draw_box_corners(
        &mut self,
        cam: &CameraBasis,
        c: &[Vec3; 8],
        color: [u8; 3],
        translucent: bool,
        fog_rgb: [u8; 3],
    ) {
        // 6 faces * 2 triangles (outward winding).
        const FACES: [[usize; 4]; 6] = [
            [4, 5, 6, 7], // +Z
            [1, 0, 3, 2], // -Z
            [5, 1, 2, 6], // +X
            [0, 4, 7, 3], // -X
            [3, 7, 6, 2], // +Y
            [0, 1, 5, 4], // -Y
        ];
        for [a, b, d, e] in FACES {
            self.draw_world_tri(cam, c[a], c[b], c[d], color, translucent, fog_rgb);
            self.draw_world_tri(cam, c[a], c[d], c[e], color, translucent, fog_rgb);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_world_tri(
        &mut self,
        cam: &CameraBasis,
        w0: Vec3,
        w1: Vec3,
        w2: Vec3,
        base_color: [u8; 3],
        translucent: bool,
        fog_rgb: [u8; 3],
    ) {
        let c0 = to_camera_space(cam, w0);
        let c1 = to_camera_space(cam, w1);
        let c2 = to_camera_space(cam, w2);

        // Quick near/far reject.
        if c0.z < NEAR_PLANE && c1.z < NEAR_PLANE && c2.z < NEAR_PLANE {
            return;
        }
        if c0.z > FAR_PLANE && c1.z > FAR_PLANE && c2.z > FAR_PLANE {
            return;
        }

        // Flat directional sun shading in world space.
        let normal = w1.sub(w0).cross(w2.sub(w0)).normalize();
        let sun = Vec3::new(0.45, 0.80, -0.38);
        let ndotl = normal.dot(sun).abs().clamp(0.0, 1.0);
        let light = 0.48 + 0.52 * ndotl;

        let avg_z = (c0.z + c1.z + c2.z) * (1.0 / 3.0);
        let fog_t = ((avg_z - 32.0) / (FAR_PLANE - 32.0)).clamp(0.0, 0.88);
        let lit = [
            ((base_color[0] as f32) * light).clamp(0.0, 255.0) as u8,
            ((base_color[1] as f32) * light).clamp(0.0, 255.0) as u8,
            ((base_color[2] as f32) * light).clamp(0.0, 255.0) as u8,
        ];
        let shaded = lerp_rgb(lit, fog_rgb, fog_t);

        // Clip against near plane (produces 0, 1, or 2 triangles).
        let mut clipped = [Vec3::new(0.0, 0.0, 0.0); 4];
        let count = clip_tri_near([c0, c1, c2], &mut clipped);
        if count >= 3 {
            self.rasterize_cam_tri(clipped[0], clipped[1], clipped[2], shaded, translucent);
        }
        if count == 4 {
            self.rasterize_cam_tri(clipped[0], clipped[2], clipped[3], shaded, translucent);
        }
    }

    fn rasterize_cam_tri(
        &mut self,
        c0: Vec3,
        c1: Vec3,
        c2: Vec3,
        color: [u8; 3],
        translucent: bool,
    ) {
        let p0 = project(c0);
        let p1 = project(c1);
        let p2 = project(c2);

        let area = edge_fn(p0, p1, p2);
        if area.abs() < 0.25 {
            return;
        }
        // Normalize winding so both double-sided terrain/thin tris rasterize cleanly.
        let (p0, p1, p2, area) = if area < 0.0 {
            (p0, p2, p1, -area)
        } else {
            (p0, p1, p2, area)
        };

        let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
        let max_x = p0[0]
            .max(p1[0])
            .max(p2[0])
            .ceil()
            .min((FB_WIDTH - 1) as f32) as usize;
        let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
        let max_y = p0[1]
            .max(p1[1])
            .max(p2[1])
            .ceil()
            .min((FB_HEIGHT - 1) as f32) as usize;

        if min_x > max_x || min_y > max_y || min_x >= FB_WIDTH || min_y >= FB_HEIGHT {
            return;
        }

        let inv_area = 1.0 / area;
        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let row = y * FB_WIDTH;
            for x in min_x..=max_x {
                // PS1-style 50% stipple + alpha blend for translucent ghost & shadows.
                if translucent && ((x ^ y) & 1) == 0 {
                    continue;
                }
                let px = x as f32 + 0.5;
                let pt = [px, py, 0.0];
                let w0 = edge_fn(p1, p2, pt);
                let w1 = edge_fn(p2, p0, pt);
                let w2 = edge_fn(p0, p1, pt);
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let z = (w0 * p0[2] + w1 * p1[2] + w2 * p2[2]) * inv_area;
                let idx = row + x;
                if z < self.depth[idx] {
                    if !translucent {
                        self.depth[idx] = z;
                    }
                    let off = idx * 4;
                    if translucent {
                        self.rgba[off] =
                            ((u16::from(self.rgba[off]) + u16::from(color[0])) / 2) as u8;
                        self.rgba[off + 1] =
                            ((u16::from(self.rgba[off + 1]) + u16::from(color[1])) / 2) as u8;
                        self.rgba[off + 2] =
                            ((u16::from(self.rgba[off + 2]) + u16::from(color[2])) / 2) as u8;
                    } else {
                        self.rgba[off] = color[0];
                        self.rgba[off + 1] = color[1];
                        self.rgba[off + 2] = color[2];
                    }
                    self.rgba[off + 3] = 255;
                }
            }
        }
    }
}

#[inline]
fn world_to_vec3(v: WorldVec3) -> Vec3 {
    Vec3::new(
        (v.x.to_bits() as f32) / 65_536.0,
        (v.y.to_bits() as f32) / 65_536.0,
        (v.z.to_bits() as f32) / 65_536.0,
    )
}

#[inline]
fn unit_fixed_to_f32(v: owo_engine_math::UnitFixed) -> f32 {
    (v.to_bits() as f32) / (owo_engine_math::UnitFixed::SCALE as f32)
}

#[inline]
fn rotate_vec3(q: FxQuat, v: Vec3) -> Vec3 {
    let qx = unit_fixed_to_f32(q.x());
    let qy = unit_fixed_to_f32(q.y());
    let qz = unit_fixed_to_f32(q.z());
    let qw = unit_fixed_to_f32(q.w());
    let qv = Vec3::new(qx, qy, qz);
    let t = qv.cross(v).scale(2.0);
    v.add(t.scale(qw)).add(qv.cross(t))
}

#[inline]
fn lerp_vec3(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    Vec3::new(
        a.x + (b.x - a.x) * t,
        a.y + (b.y - a.y) * t,
        a.z + (b.z - a.z) * t,
    )
}

#[inline]
fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        (a[0] as f32 + (b[0] as f32 - a[0] as f32) * t) as u8,
        (a[1] as f32 + (b[1] as f32 - a[1] as f32) * t) as u8,
        (a[2] as f32 + (b[2] as f32 - a[2] as f32) * t) as u8,
    ]
}

#[inline]
fn to_camera_space(cam: &CameraBasis, w: Vec3) -> Vec3 {
    let d = w.sub(cam.eye);
    Vec3::new(d.dot(cam.right), d.dot(cam.up), d.dot(cam.forward))
}

#[inline]
fn project(c: Vec3) -> [f32; 3] {
    let inv_z = 1.0 / c.z.max(NEAR_PLANE);
    let aspect = (FB_WIDTH as f32) / (FB_HEIGHT as f32);
    let ndc_x = (c.x * FOV_Y_SCALE / aspect) * inv_z;
    let ndc_y = (c.y * FOV_Y_SCALE) * inv_z;
    let sx = (ndc_x * 0.5 + 0.5) * (FB_WIDTH as f32);
    let sy = (0.5 - ndc_y * 0.5) * (FB_HEIGHT as f32);
    [sx, sy, c.z]
}

#[inline]
fn edge_fn(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> f32 {
    (c[0] - a[0]) * (b[1] - a[1]) - (c[1] - a[1]) * (b[0] - a[0])
}

fn clip_tri_near(tri: [Vec3; 3], out: &mut [Vec3; 4]) -> usize {
    let mut count = 0usize;
    for i in 0..3 {
        let a = tri[i];
        let b = tri[(i + 1) % 3];
        let a_in = a.z >= NEAR_PLANE;
        let b_in = b.z >= NEAR_PLANE;
        if a_in {
            out[count] = a;
            count += 1;
        }
        if a_in != b_in {
            let denom = b.z - a.z;
            let t = if denom.abs() > 1e-6 {
                ((NEAR_PLANE - a.z) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            out[count] = lerp_vec3(a, b, t);
            count += 1;
        }
    }
    count
}

#[inline]
fn sample_terrain_y(x_m: f32, z_m: f32) -> f32 {
    let xi = x_m.round().clamp(-16_000.0, 16_000.0) as i32;
    let zi = z_m.round().clamp(-16_000.0, 16_000.0) as i32;
    fixed_to_f32(biome_terrain_height(xi, zi))
}

#[inline]
fn biome_sky_colors(biome: BiomeId) -> ([u8; 3], [u8; 3], [u8; 3]) {
    match biome {
        BiomeId::RedRockCanyon => ([46, 94, 168], [236, 164, 118], [218, 152, 116]),
        BiomeId::DesertDunes => ([52, 118, 198], [244, 212, 146], [230, 198, 144]),
        BiomeId::AlpineMudForest => ([42, 82, 128], [164, 196, 206], [148, 174, 178]),
        BiomeId::GlacierRidge => ([34, 72, 134], [198, 224, 246], [188, 214, 236]),
    }
}

#[inline]
fn biome_ground_color(biome: BiomeId, checker: bool, corridor: bool) -> [u8; 3] {
    match (biome, corridor, checker) {
        (BiomeId::RedRockCanyon, true, false) => [178, 92, 62],
        (BiomeId::RedRockCanyon, true, true) => [164, 82, 54],
        (BiomeId::RedRockCanyon, false, false) => [146, 66, 44],
        (BiomeId::RedRockCanyon, false, true) => [134, 58, 38],

        (BiomeId::DesertDunes, true, false) => [226, 188, 116],
        (BiomeId::DesertDunes, true, true) => [212, 174, 104],
        (BiomeId::DesertDunes, false, false) => [198, 158, 92],
        (BiomeId::DesertDunes, false, true) => [186, 146, 82],

        (BiomeId::AlpineMudForest, true, false) => [102, 86, 62],
        (BiomeId::AlpineMudForest, true, true) => [92, 76, 54],
        (BiomeId::AlpineMudForest, false, false) => [62, 108, 66],
        (BiomeId::AlpineMudForest, false, true) => [54, 96, 58],

        (BiomeId::GlacierRidge, true, false) => [206, 226, 240],
        (BiomeId::GlacierRidge, true, true) => [190, 214, 232],
        (BiomeId::GlacierRidge, false, false) => [156, 194, 224],
        (BiomeId::GlacierRidge, false, true) => [142, 182, 216],
    }
}
