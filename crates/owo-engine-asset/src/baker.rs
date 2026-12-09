//! Offline PS1/N64 asset baker (`gltf` + `meshopt` + `lz4_flex`) for native host builds.
//!
//! Enforces PS1/N64 "Limit the Canvas" budgets, strict `SIM`/`RENDER` split, visual-dressing
//! isolation, and byte-reproducible `.lpak` outputs (`core.lpak` + `chunk_<blake3>.lpak`).

#![cfg(not(target_arch = "wasm32"))]

use std::collections::BTreeMap;

use gltf::texture::{MagFilter, MinFilter};
use owo_engine_sim::SurfaceTag;

use crate::budget::{BakeBudgets, DEFAULT_MAX_LOCAL_COORD, MeshClass, PbrChannel, TextureFilter};
use crate::codec::{
    SectionPayload, chunk_filename, encode_lpak, encode_palette_section, encode_render_section,
    encode_sim_section,
};
use crate::error::{BakeError, LpakError};
use crate::schema::{
    Compression, PackKind, RenderMeshDesc, RenderTextureDesc, RenderVertex, SectionTag,
    SimColliderTri, SimTrigger, hash_asset_name,
};
use crate::sim_bvh::build_static_bvh;

/// A single glTF/GLB mesh asset submitted to the offline baker.
#[derive(Clone, Debug)]
pub struct GlbMeshInput {
    pub name: String,
    pub class: MeshClass,
    pub glb_bytes: Vec<u8>,
    /// Requested CLUT bit depth (`4` for 16-color or `8` for 256-color) for any embedded textures.
    pub clut_bits: u8,
}

/// Optional standalone raw RGBA8 texture submitted to the offline baker.
#[derive(Clone, Debug)]
pub struct RawTextureInput {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
    pub clut_bits: u8,
    pub filter: TextureFilter,
}

/// Render/audio inputs for a single spatial streaming chunk (`chunk_<blake3>.lpak`).
#[derive(Clone, Debug, Default)]
pub struct ChunkInput {
    pub meshes: Vec<GlbMeshInput>,
    pub extra_textures: Vec<RawTextureInput>,
    pub extra_palette: Option<[[u8; 4]; 256]>,
    pub audio_bytes: Vec<u8>,
}

/// Complete project bake specification producing `core.lpak` + spatial `chunk_<blake3>.lpak` packs.
#[derive(Clone, Debug)]
pub struct BakerInput {
    pub world_seed: u64,
    pub colliders: Vec<SimColliderTri>,
    pub triggers: Vec<SimTrigger>,
    /// Deterministic map of script path -> Rhai (`no_float`) source text.
    pub scripts: BTreeMap<String, String>,
    /// Base 256-entry RGBA8 palette LUT bundled into `core.lpak`.
    pub base_palette: [[u8; 4]; 256],
    /// Optional fallback low-poly meshes bundled into `core.lpak`.
    pub core_fallback_meshes: Vec<GlbMeshInput>,
    /// Named spatial streaming zones -> `RENDER` + audio chunk inputs.
    pub chunks: BTreeMap<String, ChunkInput>,
}

/// A baked spatial chunk ready for content-addressed distribution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BakedChunk {
    pub zone_name: String,
    pub filename: String,
    pub content_hash: [u8; 32],
    pub bytes: Vec<u8>,
}

/// Byte-reproducible output of [`bake_project`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BakeOutput {
    pub core_bytes: Vec<u8>,
    pub core_sim_hash: [u8; 32],
    pub core_content_hash: [u8; 32],
    pub chunks: BTreeMap<String, BakedChunk>,
}

/// Quantize a single glTF `f32` coordinate into `I16F16` fixed-point after enforcing `|coord| <= limit`.
fn quantize_coord_f32(
    name: &str,
    axis: char,
    value: f32,
    budgets: &BakeBudgets,
) -> Result<i32, BakeError> {
    let limit = budgets.max_local_coord;
    if limit <= 0 || limit > DEFAULT_MAX_LOCAL_COORD {
        return Err(BakeError::CoordOutOfRange {
            name: name.to_owned(),
            axis,
            limit: DEFAULT_MAX_LOCAL_COORD,
        });
    }
    let limit_f64 = f64::from(limit);
    let v = f64::from(value);
    if !v.is_finite() || v < -limit_f64 || v > limit_f64 {
        return Err(BakeError::CoordOutOfRange {
            name: name.to_owned(),
            axis,
            limit,
        });
    }
    let scaled = (v * 65536.0).round();
    let max_bits = f64::from(limit) * 65536.0;
    if scaled < -max_bits || scaled > max_bits {
        return Err(BakeError::CoordOutOfRange {
            name: name.to_owned(),
            axis,
            limit,
        });
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(scaled as i32)
}

#[allow(clippy::cast_possible_truncation)]
fn quantize_snorm16(v: f32) -> i16 {
    if !v.is_finite() {
        return 0;
    }
    let clamped = v.clamp(-1.0, 1.0);
    (clamped * 32767.0).round() as i16
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn quantize_unorm16(v: f32) -> u16 {
    if !v.is_finite() {
        return 0;
    }
    let clamped = v.clamp(0.0, 1.0);
    (clamped * 65535.0).round() as u16
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn quantize_u8_norm(v: f32) -> u8 {
    if !v.is_finite() {
        return 255;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Deterministically quantize an RGBA8 image into a 4-bit (16-color) or 8-bit (256-color) CLUT.
fn quantize_clut(rgba8: &[u8], clut_bits: u8) -> (Vec<u8>, Vec<u8>) {
    let max_colors: usize = if clut_bits == 4 { 16 } else { 256 };
    // Count exact RGBA occurrences in a BTreeMap for 100% deterministic ordering.
    let mut freq: BTreeMap<[u8; 4], u32> = BTreeMap::new();
    for &key in rgba8.as_chunks::<4>().0 {
        *freq.entry(key).or_insert(0) += 1;
    }
    let mut ranked: Vec<([u8; 4], u32)> = freq.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut palette: Vec<[u8; 4]> = ranked
        .into_iter()
        .take(max_colors)
        .map(|(rgba, _)| rgba)
        .collect();
    while palette.len() < max_colors {
        palette.push([0, 0, 0, 255]);
    }

    let mut clut_bytes = Vec::with_capacity(max_colors * 4);
    for c in &palette {
        clut_bytes.extend_from_slice(c);
    }

    let find_nearest = |px: [u8; 4]| -> u8 {
        let mut best_idx = 0usize;
        let mut best_dist = u32::MAX;
        for (idx, &c) in palette.iter().enumerate() {
            let dr = i32::from(px[0]) - i32::from(c[0]);
            let dg = i32::from(px[1]) - i32::from(c[1]);
            let db = i32::from(px[2]) - i32::from(c[2]);
            let da = i32::from(px[3]) - i32::from(c[3]);
            let d = (dr * dr + dg * dg + db * db + da * da).unsigned_abs();
            if d < best_dist {
                best_dist = d;
                best_idx = idx;
                if d == 0 {
                    break;
                }
            }
        }
        u8::try_from(best_idx).unwrap_or(0)
    };

    let pixel_count = rgba8.len() / 4;
    let mut pixel_bytes = if clut_bits == 4 {
        Vec::with_capacity(pixel_count.div_ceil(2))
    } else {
        Vec::with_capacity(pixel_count)
    };

    if clut_bits == 4 {
        let mut iter = rgba8.as_chunks::<4>().0.iter();
        while let Some(&p0) = iter.next() {
            let i0 = find_nearest(p0) & 0x0f;
            let i1 = if let Some(&p1) = iter.next() {
                find_nearest(p1) & 0x0f
            } else {
                0
            };
            pixel_bytes.push(i0 | (i1 << 4));
        }
    } else {
        for &px in rgba8.as_chunks::<4>().0 {
            pixel_bytes.push(find_nearest(px));
        }
    }

    (clut_bytes, pixel_bytes)
}

fn image_data_to_rgba8(name: &str, img: &gltf::image::Data) -> Result<Vec<u8>, BakeError> {
    use gltf::image::Format;
    match img.format {
        Format::R8G8B8A8 => Ok(img.pixels.clone()),
        Format::R8G8B8 => {
            let mut out = Vec::with_capacity((img.pixels.len() / 3) * 4);
            for &[r, g, b] in img.pixels.as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, 255]);
            }
            Ok(out)
        }
        Format::R8 => {
            let mut out = Vec::with_capacity(img.pixels.len() * 4);
            for &r in &img.pixels {
                out.extend_from_slice(&[r, r, r, 255]);
            }
            Ok(out)
        }
        Format::R8G8 => {
            let mut out = Vec::with_capacity((img.pixels.len() / 2) * 4);
            for &[r, g] in img.pixels.as_chunks::<2>().0 {
                out.extend_from_slice(&[r, g, 0, 255]);
            }
            Ok(out)
        }
        other => Err(BakeError::InvalidGltf(format!(
            "{name}: unsupported glTF image format {other:?} (expected 8-bit R/RG/RGB/RGBA)"
        ))),
    }
}

struct BakedMeshData {
    desc: RenderMeshDesc,
    vertices: Vec<RenderVertex>,
    indices: Vec<u16>,
    textures: Vec<(RenderTextureDesc, Vec<u8>, Vec<u8>)>,
}

/// Validate and bake a single glTF/GLB mesh under PS1/N64 "Limit the Canvas" gates + `meshopt`.
fn bake_single_glb(
    input: &GlbMeshInput,
    budgets: &BakeBudgets,
) -> Result<BakedMeshData, BakeError> {
    let (doc, buffers, images) = gltf::import_slice(&input.glb_bytes)
        .map_err(|e| BakeError::InvalidGltf(format!("{}: {e}", input.name)))?;

    // 1. Reject any forbidden 4K PBR material channels across the glTF document.
    for mat in doc.materials() {
        let mat_name = mat.name().unwrap_or(&input.name);
        if mat.normal_texture().is_some() {
            return Err(BakeError::ForbiddenPbrMaterial {
                name: mat_name.to_owned(),
                channel: PbrChannel::NormalMap,
            });
        }
        if mat
            .pbr_metallic_roughness()
            .metallic_roughness_texture()
            .is_some()
        {
            return Err(BakeError::ForbiddenPbrMaterial {
                name: mat_name.to_owned(),
                channel: PbrChannel::MetallicRoughnessMap,
            });
        }
        if mat.occlusion_texture().is_some() {
            return Err(BakeError::ForbiddenPbrMaterial {
                name: mat_name.to_owned(),
                channel: PbrChannel::OcclusionMap,
            });
        }
        if mat.emissive_texture().is_some() {
            return Err(BakeError::ForbiddenPbrMaterial {
                name: mat_name.to_owned(),
                channel: PbrChannel::EmissiveMap,
            });
        }
    }

    // 2. Validate textures and samplers (POT, <= 64/128, Nearest only, 4/8-bit CLUT).
    let mut baked_textures = Vec::new();
    for tex in doc.textures() {
        let sampler = tex.sampler();
        let mag_ok = matches!(sampler.mag_filter(), None | Some(MagFilter::Nearest));
        let min_ok = matches!(sampler.min_filter(), None | Some(MinFilter::Nearest));
        let filter = if mag_ok && min_ok {
            TextureFilter::Nearest
        } else {
            TextureFilter::Linear
        };
        let img = images
            .get(tex.source().index())
            .ok_or_else(|| BakeError::InvalidGltf(format!("{}: missing image data", input.name)))?;
        let tex_name = tex.name().unwrap_or(&input.name);
        budgets.validate_texture(tex_name, img.width, img.height, input.clut_bits, filter)?;
        let rgba8 = image_data_to_rgba8(tex_name, img)?;
        let (clut, pixels) = quantize_clut(&rgba8, input.clut_bits);
        let desc = RenderTextureDesc {
            width: u16::try_from(img.width).unwrap_or(0),
            height: u16::try_from(img.height).unwrap_or(0),
            clut_bits: input.clut_bits,
            filter: TextureFilter::Nearest as u8,
            _pad: 0,
            clut_offset: 0,
            clut_len: u32::try_from(clut.len()).unwrap_or(0),
            pixel_offset: 0,
            pixel_len: u32::try_from(pixels.len()).unwrap_or(0),
        };
        baked_textures.push((desc, clut, pixels));
    }

    // 3. Extract geometry, enforce |coord| <= 16384 and triangle budgets.
    let mut vertices: Vec<RenderVertex> = Vec::new();
    let mut indices_u32: Vec<u32> = Vec::new();
    let mut texture_index = u16::MAX;

    for mesh in doc.meshes() {
        for prim in mesh.primitives() {
            if prim.mode() != gltf::mesh::Mode::Triangles {
                return Err(BakeError::InvalidGltf(format!(
                    "{}: unsupported primitive mode {:?} (expected Triangles)",
                    input.name,
                    prim.mode()
                )));
            }
            if let Some(info) = prim
                .material()
                .pbr_metallic_roughness()
                .base_color_texture()
                && texture_index == u16::MAX
            {
                texture_index = u16::try_from(info.texture().index()).unwrap_or(u16::MAX);
            }

            let reader = prim.reader(|buf| buffers.get(buf.index()).map(|b| b.0.as_slice()));
            let Some(positions) = reader.read_positions() else {
                continue;
            };
            let pos_vec: Vec<[f32; 3]> = positions.collect();
            let normals_vec: Vec<[f32; 3]> = reader
                .read_normals()
                .map(|it| it.collect())
                .unwrap_or_default();
            let uvs_vec: Vec<[f32; 2]> = reader
                .read_tex_coords(0)
                .map(|tc| tc.into_f32().collect())
                .unwrap_or_default();
            let colors_vec: Vec<[u8; 4]> = reader
                .read_colors(0)
                .map(|c| c.into_rgba_u8().collect())
                .unwrap_or_default();
            let base_color = prim.material().pbr_metallic_roughness().base_color_factor();
            let default_rgba = [
                quantize_u8_norm(base_color[0]),
                quantize_u8_norm(base_color[1]),
                quantize_u8_norm(base_color[2]),
                quantize_u8_norm(base_color[3]),
            ];

            let base_vertex =
                u32::try_from(vertices.len()).map_err(|_| BakeError::VertexIndexOverflow {
                    name: input.name.clone(),
                    vertices: vertices.len(),
                })?;

            for (i, p) in pos_vec.iter().enumerate() {
                let qx = quantize_coord_f32(&input.name, 'x', p[0], budgets)?;
                let qy = quantize_coord_f32(&input.name, 'y', p[1], budgets)?;
                let qz = quantize_coord_f32(&input.name, 'z', p[2], budgets)?;
                let n = normals_vec.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
                let uv = uvs_vec.get(i).copied().unwrap_or([0.0, 0.0]);
                let col = colors_vec.get(i).copied().unwrap_or(default_rgba);

                vertices.push(RenderVertex {
                    pos: [qx, qy, qz],
                    normal: [
                        quantize_snorm16(n[0]),
                        quantize_snorm16(n[1]),
                        quantize_snorm16(n[2]),
                        0,
                    ],
                    uv: [quantize_unorm16(uv[0]), quantize_unorm16(uv[1])],
                    color_rgba: col,
                });
            }

            let prim_idx_start = indices_u32.len();
            if let Some(read_idx) = reader.read_indices() {
                for idx in read_idx.into_u32() {
                    let v = base_vertex
                        .checked_add(idx)
                        .ok_or(BakeError::VertexIndexOverflow {
                            name: input.name.clone(),
                            vertices: vertices.len(),
                        })?;
                    if (v as usize) >= vertices.len() {
                        return Err(BakeError::InvalidGltf(format!(
                            "{}: index {v} out of range ({})",
                            input.name,
                            vertices.len()
                        )));
                    }
                    indices_u32.push(v);
                }
            } else {
                for local in 0..pos_vec.len() {
                    let local_u32 =
                        u32::try_from(local).map_err(|_| BakeError::VertexIndexOverflow {
                            name: input.name.clone(),
                            vertices: vertices.len(),
                        })?;
                    indices_u32.push(base_vertex + local_u32);
                }
            }
            if !(indices_u32.len() - prim_idx_start).is_multiple_of(3) {
                return Err(BakeError::InvalidGltf(format!(
                    "{}: primitive index count is not a multiple of 3",
                    input.name
                )));
            }
        }
    }

    if vertices.is_empty() || indices_u32.len() < 3 || !indices_u32.len().is_multiple_of(3) {
        return Err(BakeError::MissingGeometry {
            name: input.name.clone(),
        });
    }
    if vertices.len() > usize::from(u16::MAX) {
        return Err(BakeError::VertexIndexOverflow {
            name: input.name.clone(),
            vertices: vertices.len(),
        });
    }

    let tri_count = u32::try_from(indices_u32.len() / 3).unwrap_or(u32::MAX);
    budgets.validate_mesh_tris(&input.name, input.class, tri_count)?;

    // 4. Deterministic meshopt vertex-cache + vertex-fetch optimization.
    let mut opt_indices = meshopt::optimize_vertex_cache(&indices_u32, vertices.len());
    let opt_vertices = meshopt::optimize_vertex_fetch(&mut opt_indices, &vertices);

    let mut indices_u16 = Vec::with_capacity(opt_indices.len());
    for idx in opt_indices {
        let narrow = u16::try_from(idx).map_err(|_| BakeError::VertexIndexOverflow {
            name: input.name.clone(),
            vertices: opt_vertices.len(),
        })?;
        indices_u16.push(narrow);
    }

    let desc = RenderMeshDesc {
        name_hash: hash_asset_name(&input.name),
        vertex_offset: 0,
        vertex_count: u32::try_from(opt_vertices.len()).unwrap_or(0),
        index_offset: 0,
        index_count: u32::try_from(indices_u16.len()).unwrap_or(0),
        mesh_class: input.class.to_u16(),
        texture_index,
        palette_offset: 0,
        flags: 0,
    };

    Ok(BakedMeshData {
        desc,
        vertices: opt_vertices,
        indices: indices_u16,
        textures: baked_textures,
    })
}

/// Extract zero-float `SimColliderTri` collision triangles directly from a glTF/GLB mesh.
pub fn extract_sim_colliders_from_glb(
    name: &str,
    glb_bytes: &[u8],
    surface_tag: SurfaceTag,
    budgets: &BakeBudgets,
) -> Result<Vec<SimColliderTri>, BakeError> {
    let (doc, buffers, _) = gltf::import_slice(glb_bytes)
        .map_err(|e| BakeError::InvalidGltf(format!("{name}: {e}")))?;

    let mut out = Vec::new();
    for mesh in doc.meshes() {
        for prim in mesh.primitives() {
            if prim.mode() != gltf::mesh::Mode::Triangles {
                return Err(BakeError::InvalidGltf(format!(
                    "{name}: unsupported collider primitive mode {:?} (expected Triangles)",
                    prim.mode()
                )));
            }
            let reader = prim.reader(|buf| buffers.get(buf.index()).map(|b| b.0.as_slice()));
            let Some(positions) = reader.read_positions() else {
                continue;
            };
            let mut qpos: Vec<[i32; 3]> = Vec::new();
            for p in positions {
                qpos.push([
                    quantize_coord_f32(name, 'x', p[0], budgets)?,
                    quantize_coord_f32(name, 'y', p[1], budgets)?,
                    quantize_coord_f32(name, 'z', p[2], budgets)?,
                ]);
            }
            let idxs: Vec<usize> = if let Some(read_idx) = reader.read_indices() {
                read_idx.into_u32().map(|i| i as usize).collect()
            } else {
                (0..qpos.len()).collect()
            };
            if !idxs.len().is_multiple_of(3) {
                return Err(BakeError::MissingGeometry {
                    name: name.to_owned(),
                });
            }
            for &[i0, i1, i2] in idxs.as_chunks::<3>().0 {
                let Some(&a) = qpos.get(i0) else {
                    return Err(BakeError::InvalidGltf(format!(
                        "{name}: collider index out of range"
                    )));
                };
                let Some(&b) = qpos.get(i1) else {
                    return Err(BakeError::InvalidGltf(format!(
                        "{name}: collider index out of range"
                    )));
                };
                let Some(&c) = qpos.get(i2) else {
                    return Err(BakeError::InvalidGltf(format!(
                        "{name}: collider index out of range"
                    )));
                };
                out.push(SimColliderTri {
                    a,
                    b,
                    c,
                    surface_tag: surface_tag.to_u8(),
                    _pad: [0; 3],
                });
            }
        }
    }
    if out.is_empty() {
        return Err(BakeError::MissingGeometry {
            name: name.to_owned(),
        });
    }
    Ok(out)
}

fn assemble_render_section(
    chunk_label: &str,
    meshes_in: &[GlbMeshInput],
    extra_textures: &[RawTextureInput],
    budgets: &BakeBudgets,
) -> Result<(Vec<u8>, u32), BakeError> {
    // Sort meshes and extra textures canonically by name for byte-reproducible output.
    let mut sorted_meshes: Vec<&GlbMeshInput> = meshes_in.iter().collect();
    sorted_meshes.sort_by(|a, b| a.name.cmp(&b.name));

    let mut sorted_extra_tex: Vec<&RawTextureInput> = extra_textures.iter().collect();
    sorted_extra_tex.sort_by(|a, b| a.name.cmp(&b.name));

    let mut mesh_descs = Vec::new();
    let mut all_vertices = Vec::new();
    let mut all_indices = Vec::new();
    let mut tex_descs = Vec::new();
    let mut tex_blob = Vec::new();
    let mut total_tris: u32 = 0;

    for m in sorted_meshes {
        let baked = bake_single_glb(m, budgets)?;
        let tri_count = baked.desc.index_count / 3;
        total_tris = total_tris.saturating_add(tri_count);
        budgets.validate_scene_tris(total_tris)?;

        let tex_base = u16::try_from(tex_descs.len())
            .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?;
        for (mut td, clut, pixels) in baked.textures {
            td.clut_offset = u32::try_from(tex_blob.len())
                .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?;
            tex_blob.extend_from_slice(&clut);
            td.pixel_offset = u32::try_from(tex_blob.len())
                .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?;
            tex_blob.extend_from_slice(&pixels);
            tex_descs.push(td);
        }

        let mut desc = baked.desc;
        desc.vertex_offset = u32::try_from(all_vertices.len())
            .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?;
        desc.index_offset = u32::try_from(all_indices.len())
            .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?;
        if desc.texture_index != u16::MAX {
            let combined = tex_base
                .checked_add(desc.texture_index)
                .ok_or(LpakError::IntegerOverflow)?;
            if combined == u16::MAX {
                return Err(LpakError::IntegerOverflow.into());
            }
            desc.texture_index = combined;
        }
        all_vertices.extend_from_slice(&baked.vertices);
        all_indices.extend_from_slice(&baked.indices);
        mesh_descs.push(desc);
    }

    for extra in sorted_extra_tex {
        budgets.validate_texture(
            &extra.name,
            extra.width,
            extra.height,
            extra.clut_bits,
            extra.filter,
        )?;
        let expected_rgba = (extra.width as usize)
            .saturating_mul(extra.height as usize)
            .saturating_mul(4);
        if extra.rgba8.len() != expected_rgba {
            return Err(BakeError::InvalidGltf(format!(
                "{}: RGBA8 length mismatch",
                extra.name
            )));
        }
        let (clut, pixels) = quantize_clut(&extra.rgba8, extra.clut_bits);
        let clut_offset = u32::try_from(tex_blob.len())
            .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?;
        tex_blob.extend_from_slice(&clut);
        let pixel_offset = u32::try_from(tex_blob.len())
            .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?;
        tex_blob.extend_from_slice(&pixels);
        tex_descs.push(RenderTextureDesc {
            width: u16::try_from(extra.width)
                .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?,
            height: u16::try_from(extra.height)
                .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?,
            clut_bits: extra.clut_bits,
            filter: TextureFilter::Nearest as u8,
            _pad: 0,
            clut_offset,
            clut_len: u32::try_from(clut.len())
                .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?,
            pixel_offset,
            pixel_len: u32::try_from(pixels.len())
                .map_err(|_| BakeError::from(LpakError::IntegerOverflow))?,
        });
    }

    let vram_bytes =
        u32::try_from(tex_blob.len()).map_err(|_| BakeError::from(LpakError::IntegerOverflow))?;
    budgets.validate_chunk_vram(chunk_label, vram_bytes)?;

    let raw = encode_render_section(
        &mesh_descs,
        &all_vertices,
        &all_indices,
        &tex_descs,
        &tex_blob,
        vram_bytes,
    )?;
    Ok((raw, total_tris))
}

/// Canonicalize `scripts` (`BTreeMap<path, source>`) into a single deterministic UTF-8 bundle.
fn canonicalize_scripts(scripts: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    for (path, src) in scripts {
        out.push_str("// @script:");
        out.push_str(path);
        out.push('\n');
        out.push_str(src);
        if !src.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// Bake a complete project into byte-reproducible `core.lpak` + `chunk_<blake3>.lpak` packs.
pub fn bake_project(input: &BakerInput, budgets: &BakeBudgets) -> Result<BakeOutput, BakeError> {
    // 1. Validate & build canonical SIM section (100% isolated from RENDER inputs).
    if budgets.max_local_coord <= 0 || budgets.max_local_coord > DEFAULT_MAX_LOCAL_COORD {
        return Err(BakeError::CoordOutOfRange {
            name: "budgets".to_owned(),
            axis: 'c',
            limit: DEFAULT_MAX_LOCAL_COORD,
        });
    }
    let mut colliders = input.colliders.clone();
    for tri in &colliders {
        for &c in tri.a.iter().chain(tri.b.iter()).chain(tri.c.iter()) {
            budgets.validate_fixed_coord(
                "sim_collider",
                'c',
                owo_engine_math::Fixed::from_bits(c),
            )?;
        }
        let _ = tri.to_sim_triangle()?;
    }
    let bvh_nodes = build_static_bvh(&mut colliders);

    let mut triggers = input.triggers.clone();
    for (i, t) in triggers.iter().enumerate() {
        for axis in 0..3 {
            budgets.validate_fixed_coord(
                "sim_trigger",
                'c',
                owo_engine_math::Fixed::from_bits(t.min[axis]),
            )?;
            budgets.validate_fixed_coord(
                "sim_trigger",
                'c',
                owo_engine_math::Fixed::from_bits(t.max[axis]),
            )?;
            if t.min[axis] > t.max[axis] {
                return Err(LpakError::InvalidTrigger { index: i }.into());
            }
        }
    }
    triggers.sort_by_key(|t| (t.trigger_id, t.kind, t.min, t.max));

    let scripts_bundle = canonicalize_scripts(&input.scripts);
    let sim_raw = encode_sim_section(
        input.world_seed,
        &colliders,
        &bvh_nodes,
        &triggers,
        &scripts_bundle,
    )?;

    // 2. Build core.lpak (SIM + Palette + optional fallback RENDER).
    let palette_raw = encode_palette_section(&input.base_palette);
    let core_render_raw = if !input.core_fallback_meshes.is_empty() {
        let (raw, _tris) =
            assemble_render_section("core", &input.core_fallback_meshes, &[], budgets)?;
        Some(raw)
    } else {
        None
    };

    let mut core_sections = vec![
        SectionPayload {
            tag: SectionTag::Sim,
            compression: Compression::Lz4,
            raw_bytes: &sim_raw,
        },
        SectionPayload {
            tag: SectionTag::Palette,
            compression: Compression::Lz4,
            raw_bytes: &palette_raw,
        },
    ];
    if let Some(ref render_bytes) = core_render_raw {
        core_sections.push(SectionPayload {
            tag: SectionTag::Render,
            compression: Compression::Lz4,
            raw_bytes: render_bytes,
        });
    }

    let (core_bytes, core_header) = encode_lpak(PackKind::Core, &core_sections)?;
    budgets.validate_core_size(core_header.total_size)?;

    // 3. Build spatial streaming chunks (`chunk_<blake3>.lpak`) — strictly RENDER + Audio only.
    let mut chunks = BTreeMap::new();
    for (zone_name, chunk_in) in &input.chunks {
        let (render_raw, _tris) = assemble_render_section(
            zone_name,
            &chunk_in.meshes,
            &chunk_in.extra_textures,
            budgets,
        )?;
        let extra_pal_raw = chunk_in.extra_palette.as_ref().map(encode_palette_section);
        let mut chunk_sections = vec![SectionPayload {
            tag: SectionTag::Render,
            compression: Compression::Lz4,
            raw_bytes: &render_raw,
        }];
        if let Some(ref pal_bytes) = extra_pal_raw {
            chunk_sections.push(SectionPayload {
                tag: SectionTag::Palette,
                compression: Compression::Lz4,
                raw_bytes: pal_bytes,
            });
        }
        if !chunk_in.audio_bytes.is_empty() {
            chunk_sections.push(SectionPayload {
                tag: SectionTag::Audio,
                compression: Compression::Lz4,
                raw_bytes: &chunk_in.audio_bytes,
            });
        }
        let (chunk_bytes, chunk_header) = encode_lpak(PackKind::Chunk, &chunk_sections)?;
        let filename = chunk_filename(&chunk_header.content_hash);
        chunks.insert(
            zone_name.clone(),
            BakedChunk {
                zone_name: zone_name.clone(),
                filename,
                content_hash: chunk_header.content_hash,
                bytes: chunk_bytes,
            },
        );
    }

    Ok(BakeOutput {
        core_bytes,
        core_sim_hash: core_header.sim_hash,
        core_content_hash: core_header.content_hash,
        chunks,
    })
}
