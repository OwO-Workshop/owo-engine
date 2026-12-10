//! `RNDR-02` procedural low-poly SxS meshes and read-only `DrawInstance` builder.

use owo_engine_render::{
    DEFAULT_QUANT_SCALE, DrawInstance, MegaBuffer, MeshHandle, PackedVertex12, RenderError,
};
use sxs_sandbox::{ArmKind, PartTransform, SxsArticulation};

use crate::fixed_to_f32;

/// Number of `DrawInstance`s emitted per SxS vehicle:
/// `1` chassis + `4` suspension arms (`2` front A-arms + `2` rear trailing arms) +
/// `4` coilovers + `4` wheels.
pub const SXS_DRAW_INSTANCE_COUNT: usize = 13;

/// Palette indices for SxS sub-assemblies (256-entry 1D Palette LUT).
const PALETTE_CHASSIS: u8 = 1;
const PALETTE_A_ARM: u8 = 2;
const PALETTE_TRAILING_ARM: u8 = 3;
const PALETTE_COILOVER: u8 = 4;
const PALETTE_WHEEL: u8 = 5;
/// Distinct cobalt ghost palette index (`251` in the 256-entry sandbox palette LUT).
pub const PALETTE_GHOST: u8 = 251;

/// Uploaded `RNDR-02` [`MegaBuffer`] mesh handles for the SxS vehicle assembly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SxsMeshSet {
    pub chassis: MeshHandle,
    pub a_arm: MeshHandle,
    pub trailing_arm: MeshHandle,
    pub coilover: MeshHandle,
    pub wheel: MeshHandle,
    /// Aggregate triangle count across all 13 rendered instances of one SxS hero vehicle.
    pub total_hero_tris: u32,
}

/// Upload procedural PS1/N64 low-poly meshes for the SxS chassis, front A-arm, rear trailing
/// arm, coilover shock, and wheel into `mega`.
pub fn upload_sxs_meshes(mega: &mut MegaBuffer) -> Result<SxsMeshSet, RenderError> {
    let (chassis_v, chassis_i) = build_box_mesh([0.95, 0.55, 1.60], PALETTE_CHASSIS);
    let (a_arm_v, a_arm_i) = build_box_mesh([0.50, 0.06, 0.14], PALETTE_A_ARM);
    let (trailing_v, trailing_i) = build_box_mesh([0.09, 0.08, 0.50], PALETTE_TRAILING_ARM);
    let (coilover_v, coilover_i) = build_box_mesh([0.07, 0.52, 0.07], PALETTE_COILOVER);
    let (wheel_v, wheel_i) = build_wheel_mesh(0.40, 0.16, PALETTE_WHEEL);

    let chassis_tris = u32::try_from(chassis_i.len() / 3).unwrap_or(u32::MAX);
    let a_arm_tris = u32::try_from(a_arm_i.len() / 3).unwrap_or(u32::MAX);
    let trailing_tris = u32::try_from(trailing_i.len() / 3).unwrap_or(u32::MAX);
    let coilover_tris = u32::try_from(coilover_i.len() / 3).unwrap_or(u32::MAX);
    let wheel_tris = u32::try_from(wheel_i.len() / 3).unwrap_or(u32::MAX);

    let total_hero_tris = chassis_tris
        .saturating_add(a_arm_tris.saturating_mul(2))
        .saturating_add(trailing_tris.saturating_mul(2))
        .saturating_add(coilover_tris.saturating_mul(4))
        .saturating_add(wheel_tris.saturating_mul(4));

    let chassis = mega.push_mesh_12(&chassis_v, &chassis_i, DEFAULT_QUANT_SCALE)?;
    let a_arm = mega.push_mesh_12(&a_arm_v, &a_arm_i, DEFAULT_QUANT_SCALE)?;
    let trailing_arm = mega.push_mesh_12(&trailing_v, &trailing_i, DEFAULT_QUANT_SCALE)?;
    let coilover = mega.push_mesh_12(&coilover_v, &coilover_i, DEFAULT_QUANT_SCALE)?;
    let wheel = mega.push_mesh_12(&wheel_v, &wheel_i, DEFAULT_QUANT_SCALE)?;

    Ok(SxsMeshSet {
        chassis,
        a_arm,
        trailing_arm,
        coilover,
        wheel,
        total_hero_tris,
    })
}

/// Convert a read-only [`SxsArticulation`] into 13 `RNDR-02` [`DrawInstance`]s crossing the
/// `SIM -> GPU` firewall.
pub fn build_sxs_draw_instances(
    articulation: &SxsArticulation,
    meshes: &SxsMeshSet,
) -> [DrawInstance; SXS_DRAW_INSTANCE_COUNT] {
    let mut out = [DrawInstance::new(meshes.chassis, articulation.chassis.world_pos);
        SXS_DRAW_INSTANCE_COUNT];
    out[0] = to_draw_instance(meshes.chassis, &articulation.chassis, PALETTE_CHASSIS);

    for (idx, corner) in articulation.corners.iter().enumerate() {
        let base = 1 + idx * 3;
        let (arm_mesh, arm_palette) = match corner.arm_kind {
            ArmKind::FrontAArm => (meshes.a_arm, PALETTE_A_ARM),
            ArmKind::RearTrailingArm => (meshes.trailing_arm, PALETTE_TRAILING_ARM),
        };
        out[base] = to_draw_instance(arm_mesh, &corner.arm, arm_palette);
        out[base + 1] = to_draw_instance(meshes.coilover, &corner.coilover, PALETTE_COILOVER);
        out[base + 2] = to_draw_instance(meshes.wheel, &corner.wheel, PALETTE_WHEEL);
    }

    out
}

/// Convert a read-only ghost [`SxsArticulation`] into 13 `RNDR-02` [`DrawInstance`]s tinted
/// with [`PALETTE_GHOST`] so the `#tape=` ghost renders distinctly alongside the player SxS.
pub fn build_sxs_ghost_draw_instances(
    articulation: &SxsArticulation,
    meshes: &SxsMeshSet,
) -> [DrawInstance; SXS_DRAW_INSTANCE_COUNT] {
    let mut out = build_sxs_draw_instances(articulation, meshes);
    for inst in &mut out {
        inst.palette_offset = PALETTE_GHOST;
    }
    out
}

#[inline]
fn to_draw_instance(
    mesh: MeshHandle,
    transform: &PartTransform,
    palette_offset: u8,
) -> DrawInstance {
    DrawInstance {
        mesh,
        world_pos: transform.world_pos,
        rotation: transform.rotation,
        scale: [
            fixed_to_f32(transform.scale.x),
            fixed_to_f32(transform.scale.y),
            fixed_to_f32(transform.scale.z),
        ],
        palette_offset,
    }
}

/// Build an axis-aligned 12-triangle box centered at the origin with given half-extents.
fn build_box_mesh(half: [f32; 3], palette_idx: u8) -> (Vec<PackedVertex12>, Vec<u16>) {
    let [hx, hy, hz] = half;
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [0.0, 0.0, 1.0],
            [[-hx, -hy, hz], [hx, -hy, hz], [hx, hy, hz], [-hx, hy, hz]],
        ),
        (
            [0.0, 0.0, -1.0],
            [
                [hx, -hy, -hz],
                [-hx, -hy, -hz],
                [-hx, hy, -hz],
                [hx, hy, -hz],
            ],
        ),
        (
            [1.0, 0.0, 0.0],
            [[hx, -hy, hz], [hx, -hy, -hz], [hx, hy, -hz], [hx, hy, hz]],
        ),
        (
            [-1.0, 0.0, 0.0],
            [
                [-hx, -hy, -hz],
                [-hx, -hy, hz],
                [-hx, hy, hz],
                [-hx, hy, -hz],
            ],
        ),
        (
            [0.0, 1.0, 0.0],
            [[-hx, hy, hz], [hx, hy, hz], [hx, hy, -hz], [-hx, hy, -hz]],
        ),
        (
            [0.0, -1.0, 0.0],
            [
                [-hx, -hy, -hz],
                [hx, -hy, -hz],
                [hx, -hy, hz],
                [-hx, -hy, hz],
            ],
        ),
    ];

    let mut verts = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

    for (normal, corners) in faces {
        let base = u16::try_from(verts.len()).expect("box vertex count fits u16");
        for (pos, uv) in corners.into_iter().zip(uvs) {
            verts.push(PackedVertex12::pack(
                pos,
                normal,
                uv,
                palette_idx,
                0,
                DEFAULT_QUANT_SCALE,
            ));
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    (verts, indices)
}

/// Build an 8-sided low-poly wheel cylinder aligned along local `X` (32 triangles).
fn build_wheel_mesh(
    radius: f32,
    half_width: f32,
    palette_idx: u8,
) -> (Vec<PackedVertex12>, Vec<u16>) {
    const SIDES: usize = 8;
    let mut verts = Vec::with_capacity(SIDES * 4 + 2);
    let mut indices = Vec::with_capacity(SIDES * 12);

    // Side tread quads.
    for i in 0..SIDES {
        let a0 = (i as f32) * core::f32::consts::TAU / (SIDES as f32);
        let a1 = ((i + 1) as f32) * core::f32::consts::TAU / (SIDES as f32);
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        let n0 = [0.0, s0, c0];
        let n1 = [0.0, s1, c1];
        let base = u16::try_from(verts.len()).expect("wheel vertex count fits u16");
        verts.push(PackedVertex12::pack(
            [-half_width, radius * s0, radius * c0],
            n0,
            [0.0, 0.0],
            palette_idx,
            0,
            DEFAULT_QUANT_SCALE,
        ));
        verts.push(PackedVertex12::pack(
            [half_width, radius * s0, radius * c0],
            n0,
            [1.0, 0.0],
            palette_idx,
            0,
            DEFAULT_QUANT_SCALE,
        ));
        verts.push(PackedVertex12::pack(
            [half_width, radius * s1, radius * c1],
            n1,
            [1.0, 1.0],
            palette_idx,
            0,
            DEFAULT_QUANT_SCALE,
        ));
        verts.push(PackedVertex12::pack(
            [-half_width, radius * s1, radius * c1],
            n1,
            [0.0, 1.0],
            palette_idx,
            0,
            DEFAULT_QUANT_SCALE,
        ));
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    // Left (-X) and right (+X) hub caps.
    for &(x_sign, normal) in &[(-1.0_f32, [-1.0, 0.0, 0.0]), (1.0_f32, [1.0, 0.0, 0.0])] {
        let center_idx = u16::try_from(verts.len()).expect("wheel cap center fits u16");
        verts.push(PackedVertex12::pack(
            [x_sign * half_width, 0.0, 0.0],
            normal,
            [0.5, 0.5],
            palette_idx,
            0,
            DEFAULT_QUANT_SCALE,
        ));
        let rim_start = u16::try_from(verts.len()).expect("wheel cap rim fits u16");
        for i in 0..SIDES {
            let a = (i as f32) * core::f32::consts::TAU / (SIDES as f32);
            let (s, c) = a.sin_cos();
            verts.push(PackedVertex12::pack(
                [x_sign * half_width, radius * s, radius * c],
                normal,
                [0.5 + 0.5 * c, 0.5 + 0.5 * s],
                palette_idx,
                0,
                DEFAULT_QUANT_SCALE,
            ));
        }
        for i in 0..SIDES {
            let i0 = rim_start + u16::try_from(i).expect("side fits u16");
            let i1 = rim_start + u16::try_from((i + 1) % SIDES).expect("side fits u16");
            // Rim advances in (sin θ, cos θ), so (v(i0) - c) × (v(i1) - c) points -X.
            if x_sign > 0.0 {
                indices.extend_from_slice(&[center_idx, i1, i0]);
            } else {
                indices.extend_from_slice(&[center_idx, i0, i1]);
            }
        }
    }

    (verts, indices)
}

#[cfg(test)]
mod tests {
    use owo_engine_render::decode_octahedral_i8;

    use super::*;

    fn assert_outward_ccw_winding(verts: &[PackedVertex12], indices: &[u16], label: &str) {
        let (tris, rem) = indices.as_chunks::<3>();
        assert!(
            rem.is_empty(),
            "{label}: index count must be a multiple of 3"
        );
        for (tri_idx, tri) in tris.iter().enumerate() {
            let v0 = verts[usize::from(tri[0])].unpack_pos(DEFAULT_QUANT_SCALE);
            let v1 = verts[usize::from(tri[1])].unpack_pos(DEFAULT_QUANT_SCALE);
            let v2 = verts[usize::from(tri[2])].unpack_pos(DEFAULT_QUANT_SCALE);
            let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
            let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
            let cross = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            let n = decode_octahedral_i8(verts[usize::from(tri[0])].normal_oct);
            let dot = cross[0] * n[0] + cross[1] * n[1] + cross[2] * n[2];
            assert!(
                dot > 0.0,
                "{label} triangle {tri_idx} has inward/degenerate winding (dot={dot})"
            );
        }
    }

    #[test]
    fn procedural_box_and_wheel_meshes_have_outward_ccw_winding() {
        let (box_v, box_i) = build_box_mesh([0.95, 0.55, 1.60], PALETTE_CHASSIS);
        assert_outward_ccw_winding(&box_v, &box_i, "box");

        let (wheel_v, wheel_i) = build_wheel_mesh(0.40, 0.16, PALETTE_WHEEL);
        assert_outward_ccw_winding(&wheel_v, &wheel_i, "wheel");
    }
}
