//! Offline deterministic procedural GLB 2.0 generator and `.lpak` baker for `GAME-03`.
//!
//! Generates:
//! - The 4 streaming biome zones (`Red-Rock Canyon`, `Desert Dunes`, `Alpine Mud & Forest`,
//!   `Glacier Ridge`) baked as `chunk_<blake3>.lpak` packs with 256-entry 1D Palette LUTs
//!   and 64x64 8-bit CLUT `Nearest` textures.
//! - The procedural low-poly Hero SxS assembly (`core.lpak`) and 12 `Climb`/`Jump`/`Race`
//!   modular kit pieces passing all `RNDR-01` PS1/N64 baker gates offline on macOS & Linux.

#![cfg(not(target_arch = "wasm32"))]

use std::collections::BTreeMap;

use owo_engine_asset::{
    BakeBudgets, BakeError, BakeOutput, BakerInput, ChunkId, ChunkInput, GlbMeshInput, MeshClass,
    RawTextureInput, TextureFilter, bake_project,
};
use owo_engine_render::encode_rgba8_png;
use sxs_sandbox::{
    BiomeChunkMap, BiomeId, HERO_SXS_PARTS, KitCategory, MODULAR_KIT_CATALOG, ModularKitPiece,
    SANDBOX_WORLD_SEED, base_sandbox_palette, biome_palette, biome_terrain_height, biome_zone,
    build_four_biome_sim_colliders, build_four_biome_triggers,
};

use crate::fixed_to_f32;

/// Width & height of deterministic PS1/N64 biome ground/detail textures (`64x64`, POT, `Nearest`).
pub const BIOME_TEXTURE_DIM: u32 = 64;

/// Complete byte-reproducible bake output for the 4-biome SxS sandbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxBakeBundle {
    pub bake: BakeOutput,
    pub biome_chunks: BiomeChunkMap,
    /// Aggregate hero triangle count across all 14 rendered Hero SxS sub-assembly instances.
    pub aggregate_hero_tris: u32,
}

/// Pure-Rust procedural mesh accumulator serialized to a deterministic glTF 2.0 GLB binary.
#[derive(Default)]
struct MeshBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<[u8; 4]>,
    indices: Vec<u32>,
}

impl MeshBuilder {
    fn tri_count(&self) -> u32 {
        u32::try_from(self.indices.len() / 3).unwrap_or(u32::MAX)
    }

    fn push_quad(
        &mut self,
        corners: [[f32; 3]; 4],
        normal: [f32; 3],
        color: [u8; 4],
        uvs: [[f32; 2]; 4],
    ) {
        let base = u32::try_from(self.positions.len()).expect("vertex count fits u32");
        for i in 0..4 {
            self.positions.push(corners[i]);
            self.normals.push(normal);
            self.uvs.push(uvs[i]);
            self.colors.push(color);
        }
        self.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    fn push_box(&mut self, center: [f32; 3], half: [f32; 3], color: [u8; 4]) {
        let [cx, cy, cz] = center;
        let [hx, hy, hz] = half;
        let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
            (
                [0.0, 0.0, 1.0],
                [
                    [cx - hx, cy - hy, cz + hz],
                    [cx + hx, cy - hy, cz + hz],
                    [cx + hx, cy + hy, cz + hz],
                    [cx - hx, cy + hy, cz + hz],
                ],
            ),
            (
                [0.0, 0.0, -1.0],
                [
                    [cx + hx, cy - hy, cz - hz],
                    [cx - hx, cy - hy, cz - hz],
                    [cx - hx, cy + hy, cz - hz],
                    [cx + hx, cy + hy, cz - hz],
                ],
            ),
            (
                [1.0, 0.0, 0.0],
                [
                    [cx + hx, cy - hy, cz + hz],
                    [cx + hx, cy - hy, cz - hz],
                    [cx + hx, cy + hy, cz - hz],
                    [cx + hx, cy + hy, cz + hz],
                ],
            ),
            (
                [-1.0, 0.0, 0.0],
                [
                    [cx - hx, cy - hy, cz - hz],
                    [cx - hx, cy - hy, cz + hz],
                    [cx - hx, cy + hy, cz + hz],
                    [cx - hx, cy + hy, cz - hz],
                ],
            ),
            (
                [0.0, 1.0, 0.0],
                [
                    [cx - hx, cy + hy, cz + hz],
                    [cx + hx, cy + hy, cz + hz],
                    [cx + hx, cy + hy, cz - hz],
                    [cx - hx, cy + hy, cz - hz],
                ],
            ),
            (
                [0.0, -1.0, 0.0],
                [
                    [cx - hx, cy - hy, cz - hz],
                    [cx + hx, cy - hy, cz - hz],
                    [cx + hx, cy - hy, cz + hz],
                    [cx - hx, cy - hy, cz + hz],
                ],
            ),
        ];
        for (normal, corners) in faces {
            self.push_quad(corners, normal, color, uvs);
        }
    }

    fn push_wedge(&mut self, center: [f32; 3], half: [f32; 3], color: [u8; 4]) {
        let [cx, cy, cz] = center;
        let [hx, hy, hz] = half;
        let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

        // Bottom quad (-Y).
        self.push_quad(
            [
                [cx - hx, cy - hy, cz - hz],
                [cx + hx, cy - hy, cz - hz],
                [cx + hx, cy - hy, cz + hz],
                [cx - hx, cy - hy, cz + hz],
            ],
            [0.0, -1.0, 0.0],
            color,
            uvs,
        );
        // Back vertical wall (+Z).
        self.push_quad(
            [
                [cx - hx, cy - hy, cz + hz],
                [cx + hx, cy - hy, cz + hz],
                [cx + hx, cy + hy, cz + hz],
                [cx - hx, cy + hy, cz + hz],
            ],
            [0.0, 0.0, 1.0],
            color,
            uvs,
        );
        // Sloped top ramp (-Z low to +Z high), CCW outward normal (+Y, -Z).
        let slope_len = (hy * hy + hz * hz).sqrt().max(0.001);
        let slope_n = [0.0, hz / slope_len, -hy / slope_len];
        self.push_quad(
            [
                [cx - hx, cy - hy, cz - hz],
                [cx - hx, cy + hy, cz + hz],
                [cx + hx, cy + hy, cz + hz],
                [cx + hx, cy - hy, cz - hz],
            ],
            slope_n,
            color,
            uvs,
        );

        // Two triangular side cheeks (-X and +X), CCW outward normals.
        let push_tri = |b: &mut Self, p0: [f32; 3], p1: [f32; 3], p2: [f32; 3], n: [f32; 3]| {
            let base = u32::try_from(b.positions.len()).expect("vertex count fits u32");
            for (p, uv) in [(p0, [0.0, 0.0]), (p1, [1.0, 0.0]), (p2, [1.0, 1.0])] {
                b.positions.push(p);
                b.normals.push(n);
                b.uvs.push(uv);
                b.colors.push(color);
            }
            b.indices.extend_from_slice(&[base, base + 1, base + 2]);
        };
        push_tri(
            self,
            [cx - hx, cy - hy, cz - hz],
            [cx - hx, cy - hy, cz + hz],
            [cx - hx, cy + hy, cz + hz],
            [-1.0, 0.0, 0.0],
        );
        push_tri(
            self,
            [cx + hx, cy - hy, cz - hz],
            [cx + hx, cy + hy, cz + hz],
            [cx + hx, cy - hy, cz + hz],
            [1.0, 0.0, 0.0],
        );
    }

    fn push_cylinder_x(&mut self, radius: f32, half_width: f32, sides: usize, color: [u8; 4]) {
        let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        for i in 0..sides {
            let a0 = (i as f32) * core::f32::consts::TAU / (sides as f32);
            let a1 = ((i + 1) as f32) * core::f32::consts::TAU / (sides as f32);
            let (s0, c0) = a0.sin_cos();
            let (s1, c1) = a1.sin_cos();
            let mid_a = 0.5 * (a0 + a1);
            let (sm, cm) = mid_a.sin_cos();
            self.push_quad(
                [
                    [-half_width, radius * s0, radius * c0],
                    [half_width, radius * s0, radius * c0],
                    [half_width, radius * s1, radius * c1],
                    [-half_width, radius * s1, radius * c1],
                ],
                [0.0, sm, cm],
                color,
                uvs,
            );
        }

        for &(x_sign, normal) in &[(-1.0_f32, [-1.0, 0.0, 0.0]), (1.0_f32, [1.0, 0.0, 0.0])] {
            let center_idx = u32::try_from(self.positions.len()).expect("vertex count fits u32");
            self.positions.push([x_sign * half_width, 0.0, 0.0]);
            self.normals.push(normal);
            self.uvs.push([0.5, 0.5]);
            self.colors.push(color);

            let rim_start = u32::try_from(self.positions.len()).expect("vertex count fits u32");
            for i in 0..sides {
                let a = (i as f32) * core::f32::consts::TAU / (sides as f32);
                let (s, c) = a.sin_cos();
                self.positions
                    .push([x_sign * half_width, radius * s, radius * c]);
                self.normals.push(normal);
                self.uvs.push([0.5 + 0.5 * c, 0.5 + 0.5 * s]);
                self.colors.push(color);
            }
            for i in 0..sides {
                let i0 = rim_start + u32::try_from(i).expect("side fits u32");
                let i1 = rim_start + u32::try_from((i + 1) % sides).expect("side fits u32");
                if x_sign > 0.0 {
                    self.indices.extend_from_slice(&[center_idx, i1, i0]);
                } else {
                    self.indices.extend_from_slice(&[center_idx, i0, i1]);
                }
            }
        }
    }

    fn push_cylinder_y(
        &mut self,
        center: [f32; 3],
        radius: f32,
        half_height: f32,
        sides: usize,
        color: [u8; 4],
    ) {
        let [cx, cy, cz] = center;
        let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        for i in 0..sides {
            let a0 = (i as f32) * core::f32::consts::TAU / (sides as f32);
            let a1 = ((i + 1) as f32) * core::f32::consts::TAU / (sides as f32);
            let (s0, c0) = a0.sin_cos();
            let (s1, c1) = a1.sin_cos();
            let mid_a = 0.5 * (a0 + a1);
            let (sm, cm) = mid_a.sin_cos();
            // CCW outward radial normal [cm, 0.0, sm].
            self.push_quad(
                [
                    [cx + radius * c1, cy - half_height, cz + radius * s1],
                    [cx + radius * c0, cy - half_height, cz + radius * s0],
                    [cx + radius * c0, cy + half_height, cz + radius * s0],
                    [cx + radius * c1, cy + half_height, cz + radius * s1],
                ],
                [cm, 0.0, sm],
                color,
                uvs,
            );
        }
    }

    /// Encode accumulated geometry into a self-contained deterministic glTF 2.0 GLB binary.
    fn to_glb(&self, mesh_name: &str, embedded_png: Option<&[u8]>) -> Vec<u8> {
        let mut bin = Vec::new();

        let pos_offset = bin.len();
        let mut pos_min = [f32::MAX; 3];
        let mut pos_max = [f32::MIN; 3];
        for p in &self.positions {
            for axis in 0..3 {
                pos_min[axis] = pos_min[axis].min(p[axis]);
                pos_max[axis] = pos_max[axis].max(p[axis]);
                bin.extend_from_slice(&p[axis].to_le_bytes());
            }
        }
        let pos_len = bin.len() - pos_offset;

        let norm_offset = bin.len();
        for n in &self.normals {
            for c in n {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let norm_len = bin.len() - norm_offset;

        let uv_offset = bin.len();
        for uv in &self.uvs {
            for c in uv {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let uv_len = bin.len() - uv_offset;

        let col_offset = bin.len();
        for c in &self.colors {
            bin.extend_from_slice(c);
        }
        let col_len = bin.len() - col_offset;

        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let idx_offset = bin.len();
        for &i in &self.indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let idx_len = bin.len() - idx_offset;

        let mut extra_views = String::new();
        let mut extra_root = String::new();
        let mut mat_json = format!(
            r#"{{"name":"{mesh_name}_mat","pbrMetallicRoughness":{{"baseColorFactor":[1.0,1.0,1.0,1.0]"#
        );

        if let Some(png_bytes) = embedded_png {
            while !bin.len().is_multiple_of(4) {
                bin.push(0);
            }
            let img_offset = bin.len();
            bin.extend_from_slice(png_bytes);
            let img_len = png_bytes.len();
            extra_views =
                format!(r#",{{"buffer":0,"byteOffset":{img_offset},"byteLength":{img_len}}}"#);
            // 9728 = glTF NEAREST filter (PS1/N64 gate requires Nearest).
            extra_root = format!(
                r#","images":[{{"bufferView":5,"mimeType":"image/png"}}],"samplers":[{{"magFilter":9728,"minFilter":9728}}],"textures":[{{"name":"{mesh_name}_tex","sampler":0,"source":0}}]"#
            );
            mat_json.push_str(r#","baseColorTexture":{"index":0}"#);
        }
        mat_json.push_str("}}");

        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }

        let vert_count = self.positions.len();
        let idx_count = self.indices.len();
        let bin_len = bin.len();

        let json = format!(
            concat!(
                r#"{{"asset":{{"version":"2.0","generator":"sxs-procedural-baker"}},"#,
                r#""buffers":[{{"byteLength":{bin_len}}}],"#,
                r#""bufferViews":["#,
                r#"{{"buffer":0,"byteOffset":{pos_offset},"byteLength":{pos_len}}},"#,
                r#"{{"buffer":0,"byteOffset":{norm_offset},"byteLength":{norm_len}}},"#,
                r#"{{"buffer":0,"byteOffset":{uv_offset},"byteLength":{uv_len}}},"#,
                r#"{{"buffer":0,"byteOffset":{col_offset},"byteLength":{col_len}}},"#,
                r#"{{"buffer":0,"byteOffset":{idx_offset},"byteLength":{idx_len}}}{extra_views}],"#,
                r#""accessors":["#,
                r#"{{"bufferView":0,"componentType":5126,"count":{vert_count},"type":"VEC3","min":[{min0},{min1},{min2}],"max":[{max0},{max1},{max2}]}},"#,
                r#"{{"bufferView":1,"componentType":5126,"count":{vert_count},"type":"VEC3"}},"#,
                r#"{{"bufferView":2,"componentType":5126,"count":{vert_count},"type":"VEC2"}},"#,
                r#"{{"bufferView":3,"componentType":5121,"normalized":true,"count":{vert_count},"type":"VEC4"}},"#,
                r#"{{"bufferView":4,"componentType":5125,"count":{idx_count},"type":"SCALAR"}}],"#,
                r#""materials":[{mat_json}],"#,
                r#""meshes":[{{"name":"{mesh_name}","primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2,"COLOR_0":3}},"indices":4,"material":0}}]}}],"#,
                r#""nodes":[{{"mesh":0}}],"scenes":[{{"nodes":[0]}}],"scene":0{extra_root}}}"#
            ),
            bin_len = bin_len,
            pos_offset = pos_offset,
            pos_len = pos_len,
            norm_offset = norm_offset,
            norm_len = norm_len,
            uv_offset = uv_offset,
            uv_len = uv_len,
            col_offset = col_offset,
            col_len = col_len,
            idx_offset = idx_offset,
            idx_len = idx_len,
            extra_views = extra_views,
            vert_count = vert_count,
            idx_count = idx_count,
            min0 = pos_min[0],
            min1 = pos_min[1],
            min2 = pos_min[2],
            max0 = pos_max[0],
            max1 = pos_max[1],
            max2 = pos_max[2],
            mat_json = mat_json,
            mesh_name = mesh_name,
            extra_root = extra_root,
        );

        let mut json_bytes = json.into_bytes();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }

        let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(u32::try_from(total_len).expect("glb len fits u32")).to_le_bytes());
        glb.extend_from_slice(
            &(u32::try_from(json_bytes.len()).expect("json len fits u32")).to_le_bytes(),
        );
        glb.extend_from_slice(&0x4e4f_534a_u32.to_le_bytes()); // JSON
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(u32::try_from(bin.len()).expect("bin len fits u32")).to_le_bytes());
        glb.extend_from_slice(&0x004e_4942_u32.to_le_bytes()); // BIN
        glb.extend_from_slice(&bin);
        glb
    }
}

/// Generate a deterministic `64x64` PS1/N64 patterned RGBA8 texture sampled from `palette`.
fn build_biome_rgba8_texture(biome: BiomeId, palette: &[[u8; 4]; 256]) -> Vec<u8> {
    let indices: [usize; 4] = match biome {
        BiomeId::RedRockCanyon => [232, 233, 234, 235],
        BiomeId::DesertDunes => [236, 237, 238, 239],
        BiomeId::AlpineMudForest => [240, 241, 243, 244],
        BiomeId::GlacierRidge => [246, 247, 248, 255],
    };
    let mut rgba8 = Vec::with_capacity((BIOME_TEXTURE_DIM * BIOME_TEXTURE_DIM * 4) as usize);
    for y in 0..BIOME_TEXTURE_DIM {
        for x in 0..BIOME_TEXTURE_DIM {
            let pattern = ((x >> 2) ^ (y >> 2) ^ ((x + y) >> 3)) & 3;
            let color = palette[indices[pattern as usize]];
            rgba8.extend_from_slice(&color);
        }
    }
    rgba8
}

/// Build the 6 procedural low-poly Hero SxS GLB inputs (`core.lpak`) and aggregate hero tri count.
pub fn build_hero_sxs_glb_inputs() -> (Vec<GlbMeshInput>, u32) {
    let pal = base_sandbox_palette();
    let chassis_col = pal[usize::from(HERO_SXS_PARTS[0].palette_index)];
    let rollcage_col = pal[usize::from(HERO_SXS_PARTS[1].palette_index)];
    let a_arm_col = pal[usize::from(HERO_SXS_PARTS[2].palette_index)];
    let trailing_col = pal[usize::from(HERO_SXS_PARTS[3].palette_index)];
    let coilover_col = pal[usize::from(HERO_SXS_PARTS[4].palette_index)];
    let wheel_col = pal[usize::from(HERO_SXS_PARTS[5].palette_index)];

    // 1. Sculpted SxS Chassis (tub + hood + front/rear fenders + skidplate).
    let mut chassis = MeshBuilder::default();
    chassis.push_box([0.0, 0.0, 0.0], [0.85, 0.35, 1.50], chassis_col);
    chassis.push_wedge([0.0, 0.25, 1.15], [0.72, 0.22, 0.45], chassis_col);
    chassis.push_box([0.0, -0.32, 0.0], [0.68, 0.08, 1.35], trailing_col);
    chassis.push_box([-0.92, 0.12, 0.95], [0.18, 0.08, 0.42], rollcage_col);
    chassis.push_box([0.92, 0.12, 0.95], [0.18, 0.08, 0.42], rollcage_col);
    chassis.push_box([-0.92, 0.14, -0.95], [0.18, 0.08, 0.44], rollcage_col);
    chassis.push_box([0.92, 0.14, -0.95], [0.18, 0.08, 0.44], rollcage_col);

    // 2. Tubular Rollcage (4 pillars + 2 roof rails + 2 crossbars).
    let mut rollcage = MeshBuilder::default();
    for &sx in &[-0.68_f32, 0.68_f32] {
        rollcage.push_box([sx, 0.72, 0.45], [0.05, 0.42, 0.05], rollcage_col);
        rollcage.push_box([sx, 0.72, -0.65], [0.05, 0.42, 0.05], rollcage_col);
        rollcage.push_box([sx, 1.12, -0.10], [0.05, 0.05, 0.60], rollcage_col);
    }
    rollcage.push_box([0.0, 1.12, 0.45], [0.72, 0.05, 0.05], rollcage_col);
    rollcage.push_box([0.0, 1.12, -0.65], [0.72, 0.05, 0.05], rollcage_col);

    // 3. Front A-Arm (upper + lower wishbone tubes).
    let mut a_arm = MeshBuilder::default();
    a_arm.push_box([0.0, 0.04, 0.08], [0.50, 0.04, 0.05], a_arm_col);
    a_arm.push_box([0.0, -0.04, -0.08], [0.50, 0.04, 0.05], a_arm_col);

    // 4. Rear Trailing Arm (boxed arm + gusset).
    let mut trailing = MeshBuilder::default();
    trailing.push_box([0.0, 0.0, 0.0], [0.09, 0.08, 0.52], trailing_col);
    trailing.push_box([0.0, 0.06, -0.22], [0.06, 0.05, 0.24], a_arm_col);

    // 5. Coilover Shock (damper body + spring sleeve).
    let mut coilover = MeshBuilder::default();
    coilover.push_cylinder_y([0.0, 0.0, 0.0], 0.04, 0.28, 6, trailing_col);
    coilover.push_cylinder_y([0.0, 0.05, 0.0], 0.075, 0.16, 6, coilover_col);

    // 6. Off-Road Tire & Alloy Hub (12-sided cylinder).
    let mut wheel = MeshBuilder::default();
    wheel.push_cylinder_x(0.40, 0.16, 12, wheel_col);
    wheel.push_cylinder_x(0.22, 0.175, 8, trailing_col);

    let builders = [chassis, rollcage, a_arm, trailing, coilover, wheel];
    let mut aggregate_hero_tris: u32 = 0;
    let mut glbs = Vec::with_capacity(HERO_SXS_PARTS.len());

    for (part, builder) in HERO_SXS_PARTS.iter().zip(builders) {
        aggregate_hero_tris = aggregate_hero_tris
            .saturating_add(builder.tri_count().saturating_mul(part.instance_count));
        glbs.push(GlbMeshInput {
            name: part.name.to_owned(),
            class: part.mesh_class,
            glb_bytes: builder.to_glb(part.name, None),
            clut_bits: 8,
        });
    }

    (glbs, aggregate_hero_tris)
}

/// Build a single procedural low-poly modular kit GLB (`Climb`, `Jump`, or `Race`, `<= 400` tris).
pub fn build_modular_kit_glb(piece: &ModularKitPiece, palette: &[[u8; 4]; 256]) -> GlbMeshInput {
    let color = palette[usize::from(piece.palette_index)];
    let accent = palette[250];
    let hx = (piece.half_extents_dm[0] as f32) * 0.1;
    let hy = (piece.half_extents_dm[1] as f32) * 0.1;
    let hz = (piece.half_extents_dm[2] as f32) * 0.1;

    let mut mesh = MeshBuilder::default();
    match piece.category {
        KitCategory::Climb => {
            mesh.push_box([0.0, hy * 0.5, 0.0], [hx, hy * 0.5, hz], color);
            mesh.push_box(
                [0.0, hy * 1.15, hz * 0.25],
                [hx * 0.82, hy * 0.35, hz * 0.55],
                color,
            );
            mesh.push_wedge(
                [0.0, hy * 0.45, -hz * 0.65],
                [hx * 0.9, hy * 0.45, hz * 0.35],
                color,
            );
        }
        KitCategory::Jump => {
            mesh.push_wedge([0.0, hy, 0.0], [hx, hy, hz], color);
            mesh.push_box(
                [-hx * 0.92, hy * 1.15, hz * 0.4],
                [0.18, 0.25, hz * 0.35],
                accent,
            );
            mesh.push_box(
                [hx * 0.92, hy * 1.15, hz * 0.4],
                [0.18, 0.25, hz * 0.35],
                accent,
            );
        }
        KitCategory::Race => {
            if hx > 2.0 && hy > 2.0 {
                mesh.push_box([-hx * 0.9, hy, 0.0], [0.45, hy, hz], color);
                mesh.push_box([hx * 0.9, hy, 0.0], [0.45, hy, hz], color);
                mesh.push_box([0.0, hy * 1.9, 0.0], [hx, 0.55, hz], accent);
            } else {
                mesh.push_box([0.0, hy, 0.0], [hx, hy, hz], color);
                mesh.push_box([0.0, hy * 1.85, 0.0], [hx * 1.08, 0.22, hz * 1.08], accent);
            }
        }
    }

    GlbMeshInput {
        name: piece.name.to_owned(),
        class: piece.mesh_class,
        glb_bytes: mesh.to_glb(piece.name, None),
        clut_bits: 8,
    }
}

/// Build the streaming terrain GLB for one biome (`8x8` grid = 128 tris, `Nearest` 64x64 CLUT).
fn build_biome_terrain_glb(
    biome: BiomeId,
    palette: &[[u8; 4]; 256],
    png_bytes: &[u8],
) -> GlbMeshInput {
    const GRID: i32 = 8;
    let zone = biome_zone(biome);
    let step_x = (zone.max_x - zone.min_x) / GRID;
    let step_z = (zone.max_z - zone.min_z) / GRID;

    let primary_col = match biome {
        BiomeId::RedRockCanyon => palette[232],
        BiomeId::DesertDunes => palette[236],
        BiomeId::AlpineMudForest => palette[240],
        BiomeId::GlacierRidge => palette[246],
    };
    let secondary_col = match biome {
        BiomeId::RedRockCanyon => palette[235],
        BiomeId::DesertDunes => palette[238],
        BiomeId::AlpineMudForest => palette[243],
        BiomeId::GlacierRidge => palette[247],
    };

    let mut mesh = MeshBuilder::default();
    for gz in 0..GRID {
        let z0 = zone.min_z + gz * step_z;
        let z1 = z0 + step_z;
        for gx in 0..GRID {
            let x0 = zone.min_x + gx * step_x;
            let x1 = x0 + step_x;
            let color = if gx == 0 || gx == GRID - 1 {
                secondary_col
            } else {
                primary_col
            };
            let y00 = fixed_to_f32(biome_terrain_height(x0, z0));
            let y10 = fixed_to_f32(biome_terrain_height(x1, z0));
            let y11 = fixed_to_f32(biome_terrain_height(x1, z1));
            let y01 = fixed_to_f32(biome_terrain_height(x0, z1));

            let u0 = (gx as f32) / (GRID as f32);
            let u1 = ((gx + 1) as f32) / (GRID as f32);
            let v0 = (gz as f32) / (GRID as f32);
            let v1 = ((gz + 1) as f32) / (GRID as f32);

            mesh.push_quad(
                [
                    [x0 as f32, y00, z0 as f32],
                    [x0 as f32, y01, z1 as f32],
                    [x1 as f32, y11, z1 as f32],
                    [x1 as f32, y10, z0 as f32],
                ],
                [0.0, 1.0, 0.0],
                color,
                [[u0, v0], [u0, v1], [u1, v1], [u1, v0]],
            );
        }
    }

    let mesh_name = format!("{}_terrain", biome.slug());
    GlbMeshInput {
        name: mesh_name.clone(),
        class: MeshClass::Terrain,
        glb_bytes: mesh.to_glb(&mesh_name, Some(png_bytes)),
        clut_bits: 8,
    }
}

/// Build the fallback low-poly placeholder GLB bundled in `core.lpak`.
fn build_placeholder_glb(palette: &[[u8; 4]; 256]) -> GlbMeshInput {
    let mut mesh = MeshBuilder::default();
    mesh.push_box([0.0, 0.5, 0.0], [1.0, 0.5, 1.0], palette[254]);
    GlbMeshInput {
        name: "chunk_placeholder".to_owned(),
        class: MeshClass::Prop,
        glb_bytes: mesh.to_glb("chunk_placeholder", None),
        clut_bits: 8,
    }
}

/// Bake the complete 4-biome SxS sandbox into `core.lpak` + 4 `chunk_<blake3>.lpak` archives.
pub fn bake_four_biome_sandbox(budgets: &BakeBudgets) -> Result<SandboxBakeBundle, BakeError> {
    let base_pal = base_sandbox_palette();
    let (mut core_meshes, aggregate_hero_tris) = build_hero_sxs_glb_inputs();
    core_meshes.push(build_placeholder_glb(&base_pal));

    let mut scripts = BTreeMap::new();
    scripts.insert(
        "biomes/manifest.rhai".to_owned(),
        "// Deterministic 4-biome manifest\nlet BIOME_COUNT = 4;\n".to_owned(),
    );

    let mut chunks = BTreeMap::new();
    for biome in BiomeId::ALL {
        let pal = biome_palette(biome);
        let rgba8 = build_biome_rgba8_texture(biome, &pal);
        let png_bytes =
            encode_rgba8_png(BIOME_TEXTURE_DIM, BIOME_TEXTURE_DIM, &rgba8).map_err(|e| {
                BakeError::InvalidGltf(format!("{}: PNG encode failed: {e}", biome.slug()))
            })?;

        let mut meshes = Vec::with_capacity(4);
        meshes.push(build_biome_terrain_glb(biome, &pal, &png_bytes));
        for piece in MODULAR_KIT_CATALOG.iter().filter(|p| p.biome == biome) {
            meshes.push(build_modular_kit_glb(piece, &pal));
        }

        let extra_textures = vec![RawTextureInput {
            name: format!("{}_detail_clut", biome.slug()),
            width: BIOME_TEXTURE_DIM,
            height: BIOME_TEXTURE_DIM,
            rgba8,
            clut_bits: 8,
            filter: TextureFilter::Nearest,
        }];

        let audio_bytes = format!(
            r#"{{"biome":"{}","surface":"{:?}"}}"#,
            biome.slug(),
            biome.primary_surface()
        )
        .into_bytes();

        chunks.insert(
            biome.slug().to_owned(),
            ChunkInput {
                meshes,
                extra_textures,
                extra_palette: Some(pal),
                audio_bytes,
            },
        );
    }

    let input = BakerInput {
        world_seed: SANDBOX_WORLD_SEED,
        colliders: build_four_biome_sim_colliders(),
        triggers: build_four_biome_triggers(),
        scripts,
        base_palette: base_pal,
        core_fallback_meshes: core_meshes,
        chunks,
    };

    let bake = bake_project(&input, budgets)?;

    let chunk_id = |biome: BiomeId| -> ChunkId {
        let baked = bake
            .chunks
            .get(biome.slug())
            .expect("every canonical biome slug was submitted to bake_project");
        ChunkId(baked.content_hash)
    };

    let biome_chunks = BiomeChunkMap {
        red_rock_canyon: chunk_id(BiomeId::RedRockCanyon),
        desert_dunes: chunk_id(BiomeId::DesertDunes),
        alpine_mud_forest: chunk_id(BiomeId::AlpineMudForest),
        glacier_ridge: chunk_id(BiomeId::GlacierRidge),
    };

    Ok(SandboxBakeBundle {
        bake,
        biome_chunks,
        aggregate_hero_tris,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_outward_ccw(mesh: &MeshBuilder, label: &str) {
        let (tris, rem) = mesh.indices.as_chunks::<3>();
        assert!(rem.is_empty(), "{label}: indices must be a multiple of 3");
        for (idx, tri) in tris.iter().enumerate() {
            let p0 = mesh.positions[tri[0] as usize];
            let p1 = mesh.positions[tri[1] as usize];
            let p2 = mesh.positions[tri[2] as usize];
            let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let cross = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            let n = mesh.normals[tri[0] as usize];
            let dot = cross[0] * n[0] + cross[1] * n[1] + cross[2] * n[2];
            assert!(
                dot > 0.0,
                "{label} triangle {idx} has inward/degenerate winding (dot={dot})"
            );
        }
    }

    #[test]
    fn procedural_mesh_primitives_have_outward_ccw_winding() {
        let color = [200, 120, 80, 255];

        let mut b = MeshBuilder::default();
        b.push_box([0.0, 0.0, 0.0], [1.0, 0.5, 1.5], color);
        assert_outward_ccw(&b, "box");

        let mut w = MeshBuilder::default();
        w.push_wedge([0.0, 0.5, 0.0], [1.2, 0.5, 2.0], color);
        assert_outward_ccw(&w, "wedge");

        let mut cx = MeshBuilder::default();
        cx.push_cylinder_x(0.4, 0.16, 12, color);
        assert_outward_ccw(&cx, "cylinder_x");

        let mut cy = MeshBuilder::default();
        cy.push_cylinder_y([0.0, 0.0, 0.0], 0.08, 0.25, 6, color);
        assert_outward_ccw(&cy, "cylinder_y");
    }
}
