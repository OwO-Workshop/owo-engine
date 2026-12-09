//! 4-Tier verification suite (`RULE-030`) for `RNDR-01`:
//! `#[repr(C)]` `.lpak` schema, `SIM`/`RENDER` split, and PS1/N64 offline baker.

#![cfg(not(target_arch = "wasm32"))]

use std::collections::BTreeMap;

use owo_engine_asset::{
    BakeBudgets, BakeError, BakerInput, ChunkInput, Compression, GlbMeshInput, LpakArchive,
    LpakError, LpakHeader, MeshClass, PackKind, PbrChannel, RawTextureInput, RenderTextureDesc,
    SectionEntry, SectionPayload, SectionTag, SimBvhNode, SimColliderTri, SimTrigger,
    TextureFilter, bake_project, chunk_filename, encode_lpak, encode_render_section,
    encode_sim_section, extract_sim_colliders_from_glb,
};
use owo_engine_math::{Fixed, FxVec3};
use owo_engine_sim::{Sphere, SurfaceTag, Triangle, sweep_sphere_triangle};

// ---------------------------------------------------------------------------
// Minimal deterministic GLB (glTF 2.0) & PNG fixture builders (zero external I/O)
// ---------------------------------------------------------------------------

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).expect("png chunk len fits u32");
    out.extend_from_slice(&len.to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Build a valid uncompressed RGBA8 PNG of dimensions `width x height`.
fn make_png_rgba8(width: u32, height: u32, fill: [u8; 4]) -> Vec<u8> {
    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    push_png_chunk(&mut out, b"IHDR", &ihdr);

    // Raw scanlines: filter byte 0 + width * 4 bytes per row.
    let row_len = 1 + (width as usize) * 4;
    let mut raw = Vec::with_capacity(row_len * (height as usize));
    for y in 0..height {
        raw.push(0);
        for x in 0..width {
            let shade = u8::try_from((x.wrapping_add(y)) & 0x03).unwrap_or(0);
            raw.extend_from_slice(&[fill[0].wrapping_add(shade), fill[1], fill[2], fill[3]]);
        }
    }

    // Wrap raw scanlines in valid zlib stored blocks (max 65535 bytes per block).
    let mut zlib = vec![0x78, 0x01];
    let mut pos = 0usize;
    while pos < raw.len() {
        let chunk_len = (raw.len() - pos).min(65535);
        let is_final = if pos + chunk_len == raw.len() {
            1u8
        } else {
            0u8
        };
        zlib.push(is_final);
        let len_u16 = u16::try_from(chunk_len).expect("chunk <= 65535");
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_png_chunk(&mut out, b"IDAT", &zlib);
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

#[derive(Clone)]
struct GlbSpec {
    tris: u32,
    coord_offset: [f32; 3],
    texture: Option<(u32, u32, u32, [u8; 4])>, // (w, h, glTF filter code 9728=Nearest / 9729=Linear, rgba)
    pbr_channel: Option<&'static str>, // "normalTexture" | "metallicRoughnessTexture" | "occlusionTexture" | "emissiveTexture"
}

impl Default for GlbSpec {
    fn default() -> Self {
        Self {
            tris: 4,
            coord_offset: [0.0, 0.0, 0.0],
            texture: None,
            pbr_channel: None,
        }
    }
}

/// Construct a valid GLB 2.0 binary matching `spec`.
fn build_glb(spec: &GlbSpec) -> Vec<u8> {
    // Generate `spec.tris` triangles sharing a grid/fan of vertices.
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let [ox, oy, oz] = spec.coord_offset;
    for t in 0..spec.tris {
        let base = u32::try_from(positions.len()).expect("vertex count fits u32");
        let shift = (t % 64) as f32 * 0.25;
        let row = (t / 64) as f32 * 0.25;
        positions.push([ox + shift, oy + row, oz]);
        positions.push([ox + shift + 0.2, oy + row, oz]);
        positions.push([ox + shift, oy + row + 0.2, oz]);
        indices.extend_from_slice(&[base, base + 1, base + 2]);
    }

    let mut bin = Vec::new();
    let pos_offset = bin.len();
    for p in &positions {
        for &c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let pos_len = bin.len() - pos_offset;

    let idx_offset = bin.len();
    for &i in &indices {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    let idx_len = bin.len() - idx_offset;

    let mut extra_views = String::new();
    let mut extra_root = String::new();
    let mut mat_json = String::from(
        r#"{"name":"mat0","pbrMetallicRoughness":{"baseColorFactor":[0.8,0.6,0.4,1.0]"#,
    );

    if let Some((w, h, filter, fill)) = spec.texture {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let png = make_png_rgba8(w, h, fill);
        let img_offset = bin.len();
        bin.extend_from_slice(&png);
        let img_len = png.len();
        extra_views =
            format!(r#",{{"buffer":0,"byteOffset":{img_offset},"byteLength":{img_len}}}"#);
        extra_root = format!(
            r#","images":[{{"bufferView":2,"mimeType":"image/png"}}],"samplers":[{{"magFilter":{filter},"minFilter":{filter}}}],"textures":[{{"sampler":0,"source":0,"name":"tex0"}}]"#
        );
        match spec.pbr_channel {
            Some("metallicRoughnessTexture") => {
                mat_json.push_str(r#","metallicRoughnessTexture":{"index":0}}}"#);
            }
            Some(ch) => {
                mat_json.push_str(&format!(r#"}},"{ch}":{{"index":0}}}}"#));
            }
            None => {
                mat_json.push_str(r#","baseColorTexture":{"index":0}}}"#);
            }
        }
    } else {
        mat_json.push_str("}}");
    }

    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let min_x = ox;
    let min_y = oy;
    let min_z = oz;
    let max_x = ox + 16.0;
    let max_y = oy + 16.0;
    let max_z = oz + 1.0;

    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{bin_len}}}],"bufferViews":[{{"buffer":0,"byteOffset":{pos_offset},"byteLength":{pos_len},"target":34962}},{{"buffer":0,"byteOffset":{idx_offset},"byteLength":{idx_len},"target":34963}}{extra_views}],"accessors":[{{"bufferView":0,"componentType":5126,"count":{vcount},"type":"VEC3","min":[{min_x},{min_y},{min_z}],"max":[{max_x},{max_y},{max_z}]}},{{"bufferView":1,"componentType":5125,"count":{icount},"type":"SCALAR"}}],"materials":[{mat_json}],"meshes":[{{"name":"mesh0","primitives":[{{"attributes":{{"POSITION":0}},"indices":1,"material":0}}]}}],"nodes":[{{"mesh":0}}],"scenes":[{{"nodes":[0]}}],"scene":0{extra_root}}}"#,
        bin_len = bin.len(),
        vcount = positions.len(),
        icount = indices.len(),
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
    // JSON chunk
    glb.extend_from_slice(&(u32::try_from(json_bytes.len()).expect("json len")).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    // BIN chunk
    glb.extend_from_slice(&(u32::try_from(bin.len()).expect("bin len")).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    glb.extend_from_slice(&bin);
    glb
}

fn sample_palette(seed_offset: u8) -> [[u8; 4]; 256] {
    let mut pal = [[0u8; 4]; 256];
    for (i, entry) in pal.iter_mut().enumerate() {
        let v = u8::try_from(i).unwrap_or(0).wrapping_add(seed_offset);
        *entry = [v, v.wrapping_mul(3), v.wrapping_mul(7), 255];
    }
    pal
}

fn sample_colliders() -> Vec<SimColliderTri> {
    let ground = Triangle::new(
        FxVec3::new(Fixed::from_int(-100), Fixed::ZERO, Fixed::from_int(-100)),
        FxVec3::new(Fixed::from_int(100), Fixed::ZERO, Fixed::from_int(-100)),
        FxVec3::new(Fixed::from_int(0), Fixed::ZERO, Fixed::from_int(100)),
        SurfaceTag::Rock,
    );
    let ramp = Triangle::new(
        FxVec3::new(Fixed::from_int(10), Fixed::ZERO, Fixed::from_int(0)),
        FxVec3::new(Fixed::from_int(20), Fixed::from_int(4), Fixed::from_int(0)),
        FxVec3::new(Fixed::from_int(10), Fixed::ZERO, Fixed::from_int(10)),
        SurfaceTag::Sand,
    );
    vec![
        SimColliderTri::from_sim_triangle(ground),
        SimColliderTri::from_sim_triangle(ramp),
    ]
}

fn sample_baker_input() -> BakerInput {
    let mut scripts = BTreeMap::new();
    scripts.insert(
        "rules/mode.rhai".to_owned(),
        "fn on_tick(t) { t + 1 }".to_owned(),
    );
    scripts.insert(
        "bots/driver.rhai".to_owned(),
        "fn steer(yaw) { yaw }".to_owned(),
    );

    let mut chunks = BTreeMap::new();
    chunks.insert(
        "red_rock_canyon".to_owned(),
        ChunkInput {
            meshes: vec![
                GlbMeshInput {
                    name: "sxs_hero".to_owned(),
                    class: MeshClass::Hero,
                    glb_bytes: build_glb(&GlbSpec {
                        tris: 120,
                        texture: Some((64, 64, 9728, [200, 80, 40, 255])),
                        ..Default::default()
                    }),
                    clut_bits: 8,
                },
                GlbMeshInput {
                    name: "boulder_prop".to_owned(),
                    class: MeshClass::Prop,
                    glb_bytes: build_glb(&GlbSpec {
                        tris: 48,
                        texture: Some((32, 32, 9728, [120, 90, 70, 255])),
                        ..Default::default()
                    }),
                    clut_bits: 4,
                },
            ],
            extra_textures: vec![],
            extra_palette: None,
            audio_bytes: b"OWO_SFXR_CANYON_V1".to_vec(),
        },
    );

    BakerInput {
        world_seed: 0x00C0_FFEE_1337,
        colliders: sample_colliders(),
        triggers: vec![SimTrigger {
            min: [0, 0, 0],
            max: [Fixed::from_int(10).to_bits(); 3],
            trigger_id: 1,
            kind: 2,
        }],
        scripts,
        base_palette: sample_palette(0),
        core_fallback_meshes: vec![GlbMeshInput {
            name: "fallback_cube".to_owned(),
            class: MeshClass::Prop,
            glb_bytes: build_glb(&GlbSpec {
                tris: 12,
                ..Default::default()
            }),
            clut_bits: 4,
        }],
        chunks,
    }
}

// ===========================================================================
// Tier 1 (Unit, < 1 s): PS1/N64 "Limit the Canvas" budget & schema gates
// ===========================================================================

#[test]
fn tier1_rejects_oversized_hero_and_prop_meshes() {
    let budgets = BakeBudgets::default();

    // Hero > 3,000 tris rejected.
    let mut input = sample_baker_input();
    input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
        name: "bloated_hero".to_owned(),
        class: MeshClass::Hero,
        glb_bytes: build_glb(&GlbSpec {
            tris: 3_001,
            ..Default::default()
        }),
        clut_bits: 8,
    }];
    let err = bake_project(&input, &budgets).expect_err("hero > 3000 tris must fail");
    assert!(matches!(
        err,
        BakeError::MeshTriBudgetExceeded {
            class: MeshClass::Hero,
            tris: 3_001,
            max_tris: 3_000,
            ..
        }
    ));

    // Strict preset rejects hero > 1,500 tris.
    input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
        name: "mid_hero".to_owned(),
        class: MeshClass::Hero,
        glb_bytes: build_glb(&GlbSpec {
            tris: 1_501,
            ..Default::default()
        }),
        clut_bits: 8,
    }];
    let err =
        bake_project(&input, &BakeBudgets::strict()).expect_err("strict hero > 1500 must fail");
    assert!(matches!(
        err,
        BakeError::MeshTriBudgetExceeded {
            class: MeshClass::Hero,
            tris: 1_501,
            max_tris: 1_500,
            ..
        }
    ));

    // Prop > 400 tris rejected.
    input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
        name: "bloated_prop".to_owned(),
        class: MeshClass::Prop,
        glb_bytes: build_glb(&GlbSpec {
            tris: 401,
            ..Default::default()
        }),
        clut_bits: 4,
    }];
    let err = bake_project(&input, &budgets).expect_err("prop > 400 tris must fail");
    assert!(matches!(
        err,
        BakeError::MeshTriBudgetExceeded {
            class: MeshClass::Prop,
            tris: 401,
            max_tris: 400,
            ..
        }
    ));
}

#[test]
fn tier1_rejects_non_pot_oversized_and_linear_textures() {
    let budgets = BakeBudgets::default();

    // Non-POT texture (100x64)
    let mut input = sample_baker_input();
    input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
        name: "non_pot_mesh".to_owned(),
        class: MeshClass::Prop,
        glb_bytes: build_glb(&GlbSpec {
            tris: 4,
            texture: Some((100, 64, 9728, [255, 0, 0, 255])),
            ..Default::default()
        }),
        clut_bits: 8,
    }];
    assert!(matches!(
        bake_project(&input, &budgets),
        Err(BakeError::TextureNonPowerOfTwo {
            width: 100,
            height: 64,
            ..
        })
    ));

    // Oversized texture (256x256 > 128)
    input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
        name: "oversized_tex_mesh".to_owned(),
        class: MeshClass::Prop,
        glb_bytes: build_glb(&GlbSpec {
            tris: 4,
            texture: Some((256, 256, 9728, [0, 255, 0, 255])),
            ..Default::default()
        }),
        clut_bits: 8,
    }];
    assert!(matches!(
        bake_project(&input, &budgets),
        Err(BakeError::TextureTooLarge {
            width: 256,
            height: 256,
            max_dim: 128,
            ..
        })
    ));

    // Non-Nearest filter (9729 = Linear)
    input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
        name: "linear_tex_mesh".to_owned(),
        class: MeshClass::Prop,
        glb_bytes: build_glb(&GlbSpec {
            tris: 4,
            texture: Some((64, 64, 9729, [0, 0, 255, 255])),
            ..Default::default()
        }),
        clut_bits: 8,
    }];
    assert!(matches!(
        bake_project(&input, &budgets),
        Err(BakeError::TextureFilterNotNearest { .. })
    ));

    // Invalid CLUT bits (16-bit rejected; only 4 or 8 allowed)
    input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
        name: "bad_clut".to_owned(),
        class: MeshClass::Prop,
        glb_bytes: build_glb(&GlbSpec {
            tris: 4,
            texture: Some((64, 64, 9728, [255, 255, 0, 255])),
            ..Default::default()
        }),
        clut_bits: 16,
    }];
    assert!(matches!(
        bake_project(&input, &budgets),
        Err(BakeError::TextureInvalidClutBits { bits: 16, .. })
    ));
}

#[test]
fn tier1_rejects_all_forbidden_pbr_channels() {
    let budgets = BakeBudgets::default();
    let cases = [
        ("normalTexture", PbrChannel::NormalMap),
        ("metallicRoughnessTexture", PbrChannel::MetallicRoughnessMap),
        ("occlusionTexture", PbrChannel::OcclusionMap),
        ("emissiveTexture", PbrChannel::EmissiveMap),
    ];

    for (channel_key, expected_channel) in cases {
        let mut input = sample_baker_input();
        input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
            name: format!("pbr_{channel_key}"),
            class: MeshClass::Prop,
            glb_bytes: build_glb(&GlbSpec {
                tris: 4,
                texture: Some((64, 64, 9728, [128, 128, 255, 255])),
                pbr_channel: Some(channel_key),
                ..Default::default()
            }),
            clut_bits: 8,
        }];
        let err = bake_project(&input, &budgets).expect_err("PBR channel must be rejected");
        assert_eq!(
            err,
            BakeError::ForbiddenPbrMaterial {
                name: "mat0".to_owned(),
                channel: expected_channel,
            }
        );
    }
}

#[test]
fn tier1_rejects_local_coords_outside_16384() {
    let budgets = BakeBudgets::default();

    // Positive overflow (+16385.0)
    let mut input = sample_baker_input();
    input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
        name: "far_mesh".to_owned(),
        class: MeshClass::Prop,
        glb_bytes: build_glb(&GlbSpec {
            tris: 2,
            coord_offset: [16_385.0, 0.0, 0.0],
            ..Default::default()
        }),
        clut_bits: 4,
    }];
    assert!(matches!(
        bake_project(&input, &budgets),
        Err(BakeError::CoordOutOfRange {
            axis: 'x',
            limit: 16_384,
            ..
        })
    ));

    // Negative overflow (-16385.0) in SIM collider extraction
    let glb_neg = build_glb(&GlbSpec {
        tris: 2,
        coord_offset: [0.0, -16_385.0, 0.0],
        ..Default::default()
    });
    assert!(matches!(
        extract_sim_colliders_from_glb("neg_col", &glb_neg, SurfaceTag::Rock, &budgets),
        Err(BakeError::CoordOutOfRange {
            axis: 'y',
            limit: 16_384,
            ..
        })
    ));
}

#[test]
fn tier1_rejects_core_pack_oversize_and_chunk_sim_leak() {
    // Core pack size gate
    let input = sample_baker_input();
    let tiny_budgets = BakeBudgets {
        max_core_pack_bytes: 64,
        ..BakeBudgets::default()
    };
    assert!(matches!(
        bake_project(&input, &tiny_budgets),
        Err(BakeError::CorePackTooLarge { max_size: 64, .. })
    ));

    // Chunk pack must NEVER contain a SIM section.
    let err = encode_lpak(
        PackKind::Chunk,
        &[SectionPayload {
            tag: SectionTag::Sim,
            compression: Compression::None,
            raw_bytes: b"illegal sim in chunk",
        }],
    )
    .expect_err("chunk containing SIM must fail");
    assert_eq!(err, LpakError::ChunkContainsSimSection);

    // Core pack must contain a SIM section.
    let err = encode_lpak(
        PackKind::Core,
        &[SectionPayload {
            tag: SectionTag::Palette,
            compression: Compression::None,
            raw_bytes: &[0u8; 1024],
        }],
    )
    .expect_err("core missing SIM must fail");
    assert_eq!(err, LpakError::CoreMissingSimSection);
}

// ===========================================================================
// Tier 2 (Integration, 1–5 s): Byte-reproducibility & visual-dressing isolation
// ===========================================================================

#[test]
fn tier2_byte_reproducible_rebakes_and_visual_dressing_isolation() {
    let budgets = BakeBudgets::default();
    let input_a = sample_baker_input();

    // Build an identical project with reversed mesh and collider input order to prove canonical sorting.
    let mut input_b = sample_baker_input();
    input_b.colliders.reverse();
    input_b
        .chunks
        .get_mut("red_rock_canyon")
        .unwrap()
        .meshes
        .reverse();

    let out_a = bake_project(&input_a, &budgets).expect("bake A");
    let out_b = bake_project(&input_b, &budgets).expect("bake B");

    // Byte-identical core.lpak (< 2 MiB) and chunk_<blake3>.lpak.
    assert!(
        out_a.core_bytes.len() <= 2 * 1024 * 1024,
        "core.lpak must stay under 2 MiB"
    );
    assert_eq!(out_a.core_bytes, out_b.core_bytes);
    assert_eq!(out_a.core_sim_hash, out_b.core_sim_hash);
    assert_eq!(out_a.core_content_hash, out_b.core_content_hash);
    assert_eq!(out_a.chunks, out_b.chunks);

    let chunk_a = &out_a.chunks["red_rock_canyon"];
    assert_eq!(chunk_a.filename, chunk_filename(&chunk_a.content_hash));
    assert!(chunk_a.filename.starts_with("chunk_"));
    assert!(chunk_a.filename.ends_with(".lpak"));

    // Visual-dressing isolation: mutate render meshes, palette, extra texture, and audio ONLY.
    let mut dressed = sample_baker_input();
    dressed.base_palette = sample_palette(99);
    dressed.core_fallback_meshes[0].glb_bytes = build_glb(&GlbSpec {
        tris: 24,
        coord_offset: [1.0, 2.0, 3.0],
        ..Default::default()
    });
    let canyon = dressed.chunks.get_mut("red_rock_canyon").unwrap();
    canyon.audio_bytes = b"REMIXED_AUDIO_BANK_V2".to_vec();
    canyon.extra_textures.push(RawTextureInput {
        name: "decal_mud".to_owned(),
        width: 64,
        height: 64,
        rgba8: vec![120; 64 * 64 * 4],
        clut_bits: 4,
        filter: TextureFilter::Nearest,
    });

    let out_dressed = bake_project(&dressed, &budgets).expect("bake dressed");

    // Visual dressing changed core & chunk content hashes, but SIM hash is 100% unchanged!
    assert_ne!(out_a.core_content_hash, out_dressed.core_content_hash);
    assert_ne!(
        out_a.chunks["red_rock_canyon"].content_hash,
        out_dressed.chunks["red_rock_canyon"].content_hash
    );
    assert_eq!(
        out_a.core_sim_hash, out_dressed.core_sim_hash,
        "visual-dressing edits MUST NEVER alter SIM hash"
    );

    // Round-trip decode both core.lpak and chunk_<blake3>.lpak.
    let core_arch = LpakArchive::parse(&out_dressed.core_bytes).expect("parse core");
    assert_eq!(core_arch.pack_kind(), PackKind::Core);
    assert_eq!(core_arch.canonical_filename(), "core.lpak");
    let pal = core_arch
        .decode_palette()
        .expect("decode palette")
        .expect("palette present");
    assert_eq!(pal.entries, dressed.base_palette);

    let chunk_bytes = &out_dressed.chunks["red_rock_canyon"].bytes;
    let chunk_arch = LpakArchive::parse(chunk_bytes).expect("parse chunk");
    assert_eq!(chunk_arch.pack_kind(), PackKind::Chunk);
    assert_eq!(chunk_arch.header().sim_hash, [0u8; 32]);
    let render = chunk_arch
        .decode_render()
        .expect("decode render")
        .expect("render present");
    assert_eq!(render.meshes.len(), 2);
    assert_eq!(render.textures.len(), 3); // 2 embedded + 1 extra CLUT texture
}

// ===========================================================================
// Tier 3 (Sim, 2–10 s): Deterministic load into owo-engine-sim & map_hash parity
// ===========================================================================

#[test]
fn tier3_sim_section_loads_into_owo_engine_sim_and_runs_collision() {
    let budgets = BakeBudgets::default();
    let mut input = sample_baker_input();
    // Also extract colliders directly from a GLB to verify end-to-end glTF -> SIM pipeline.
    let col_glb = build_glb(&GlbSpec {
        tris: 6,
        coord_offset: [0.0, 0.0, 0.0],
        ..Default::default()
    });
    let extra_cols =
        extract_sim_colliders_from_glb("terrain_col", &col_glb, SurfaceTag::Mud, &budgets)
            .expect("extract colliders");
    input.colliders.extend(extra_cols);

    let baked = bake_project(&input, &budgets).expect("bake");
    let archive = LpakArchive::parse(&baked.core_bytes).expect("parse core");
    let sim = archive.decode_sim().expect("decode sim");

    assert_eq!(sim.sim_hash, baked.core_sim_hash);
    assert_eq!(sim.colliders.len(), input.colliders.len());
    assert!(!sim.bvh_nodes.is_empty());
    assert!(sim.scripts_utf8.contains("fn on_tick(t)"));

    // Load into owo-engine-sim SimHeader & Triangle primitives.
    let sim_header = sim.into_sim_header(input.world_seed);
    assert_eq!(sim_header.map_hash, baked.core_sim_hash);
    assert_eq!(sim_header.world_seed, input.world_seed);

    let sim_tris = sim.to_sim_triangles().expect("convert to sim triangles");
    // Drop a sphere onto the baked ground triangle at (0, 5, 0) -> (0, -5, 0).
    let mut hit_rock = false;
    for &tri in &sim_tris {
        if let Some(hit) = sweep_sphere_triangle(
            Sphere::new(
                FxVec3::new(Fixed::ZERO, Fixed::from_int(5), Fixed::ZERO),
                Fixed::ONE,
            ),
            FxVec3::new(Fixed::ZERO, Fixed::from_int(-10), Fixed::ZERO),
            tri,
        ) && hit.surface == SurfaceTag::Rock
        {
            hit_rock = true;
        }
    }
    assert!(hit_rock, "swept sphere must hit baked Rock ground triangle");
}

// ===========================================================================
// Tier 4 (Agent Fuzzing): Corrupt/truncated .lpak & malformed glTF zero-panic gate
// ===========================================================================

#[test]
fn tier4_fuzz_corrupt_truncated_lpak_and_malformed_gltf_zero_panics() {
    let budgets = BakeBudgets::default();
    let baked = bake_project(&sample_baker_input(), &budgets).expect("bake baseline");

    // 1. Every prefix truncation of core.lpak must fail closed without panicking.
    for len in 0..baked.core_bytes.len() {
        let res = LpakArchive::parse(&baked.core_bytes[..len]);
        assert!(res.is_err(), "truncated core.lpak len={len} must fail");
    }

    // 2. Deterministic xorshift64 fuzzing: bit flips, zip-bomb raw_size, OOB offsets, bad tags.
    let mut state: u64 = 0xDEAD_BEEF_CAFE_BABEu64;
    let mut next_u64 = || -> u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for iter in 0..512 {
        let mut buf = baked.core_bytes.clone();
        let flips = usize::try_from((next_u64() % 4) + 1).unwrap_or(1);
        for _ in 0..flips {
            let pos = usize::try_from(next_u64() % (buf.len() as u64)).unwrap_or(0);
            let mask = u8::try_from((next_u64() % 255) + 1).unwrap_or(1);
            buf[pos] ^= mask;
        }
        if let Ok(arch) = LpakArchive::parse(&buf) {
            let _ = arch.decode_sim();
            let _ = arch.decode_render();
            let _ = arch.decode_palette();
        }
        // Also test completely random byte slices of varying lengths.
        let rlen = usize::try_from(next_u64() % 300).unwrap_or(0);
        let rand_buf: Vec<u8> = (0..rlen)
            .map(|_| u8::try_from(next_u64() & 0xff).unwrap_or(0))
            .collect();
        let _ = LpakArchive::parse(&rand_buf);

        // Also fuzz malformed GLB inputs into the offline baker (zero panics!).
        if iter < 128 {
            let glb_in = GlbMeshInput {
                name: format!("fuzz_{iter}"),
                class: MeshClass::Prop,
                glb_bytes: rand_buf,
                clut_bits: 8,
            };
            let mut bad_input = sample_baker_input();
            bad_input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![glb_in];
            let _ = bake_project(&bad_input, &budgets);
        }
    }

    // 3. Explicit zip-bomb raw_size attack (header claims 1 TiB decompressed size).
    let mut bomb = baked.core_bytes.clone();
    let entry_offset = core::mem::size_of::<LpakHeader>();
    let raw_size_offset = entry_offset + 24; // offset of `raw_size` in SectionEntry
    assert_eq!(core::mem::size_of::<SectionEntry>(), 64);
    bomb[raw_size_offset..raw_size_offset + 8]
        .copy_from_slice(&(1024u64 * 1024 * 1024 * 1024).to_le_bytes());
    let err = LpakArchive::parse(&bomb).expect_err("zip-bomb raw_size must be rejected");
    assert!(matches!(err, LpakError::SectionRawSizeExceeded { .. }));

    // 4. Inner-section decoder fuzzing (valid outer envelope, mutated SIM/RENDER/PALETTE payloads).
    let core_arch = LpakArchive::parse(&baked.core_bytes).expect("parse baseline core");
    let valid_sim = core_arch
        .read_section_bytes(SectionTag::Sim)
        .expect("read sim")
        .expect("sim present");
    let chunk_arch =
        LpakArchive::parse(&baked.chunks["red_rock_canyon"].bytes).expect("parse baseline chunk");
    let valid_render = chunk_arch
        .read_section_bytes(SectionTag::Render)
        .expect("read render")
        .expect("render present");

    for _ in 0..128 {
        let mut bad_sim = valid_sim.clone();
        let pos = usize::try_from(next_u64() % (bad_sim.len() as u64)).unwrap_or(0);
        bad_sim[pos] ^= u8::try_from((next_u64() % 255) + 1).unwrap_or(1);
        if let Ok((wrapped, _)) = encode_lpak(
            PackKind::Core,
            &[SectionPayload {
                tag: SectionTag::Sim,
                compression: Compression::None,
                raw_bytes: &bad_sim,
            }],
        ) && let Ok(arch) = LpakArchive::parse(&wrapped)
        {
            let _ = arch.decode_sim();
        }

        let mut bad_render = valid_render.clone();
        let rpos = usize::try_from(next_u64() % (bad_render.len() as u64)).unwrap_or(0);
        bad_render[rpos] ^= u8::try_from((next_u64() % 255) + 1).unwrap_or(1);
        if let Ok((wrapped, _)) = encode_lpak(
            PackKind::Chunk,
            &[SectionPayload {
                tag: SectionTag::Render,
                compression: Compression::None,
                raw_bytes: &bad_render,
            }],
        ) && let Ok(arch) = LpakArchive::parse(&wrapped)
        {
            let _ = arch.decode_render();
        }
    }
}

#[test]
fn tier1_ratchet_scene_vram_odd_tris_mode_and_budget_bounds() {
    // 1. Odd-triangle (1 tri = 3 u16 indices) 2-byte alignment padding round-trip.
    let mut input = sample_baker_input();
    input.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
        name: "single_tri".to_owned(),
        class: MeshClass::Prop,
        glb_bytes: build_glb(&GlbSpec {
            tris: 1,
            texture: Some((16, 16, 9728, [10, 20, 30, 255])),
            ..Default::default()
        }),
        clut_bits: 4,
    }];
    let out = bake_project(&input, &BakeBudgets::default()).expect("odd-tri bake");
    let chunk_arch = LpakArchive::parse(&out.chunks["red_rock_canyon"].bytes).expect("parse");
    let render = chunk_arch
        .decode_render()
        .expect("decode render")
        .expect("render");
    assert_eq!(render.indices.len(), 3);
    assert_eq!(render.textures.len(), 1);

    // 2. Scene triangle budget gate.
    let tight_scene = BakeBudgets {
        max_scene_tris: 100,
        ..BakeBudgets::default()
    };
    assert!(matches!(
        bake_project(&sample_baker_input(), &tight_scene),
        Err(BakeError::SceneTriBudgetExceeded { max_tris: 100, .. })
    ));

    // 3. Chunk VRAM budget gate.
    let tight_vram = BakeBudgets {
        max_chunk_vram_bytes: 512,
        ..BakeBudgets::default()
    };
    assert!(matches!(
        bake_project(&sample_baker_input(), &tight_vram),
        Err(BakeError::ChunkVramExceeded { max_bytes: 512, .. })
    ));

    // 4. Reject BakeBudgets configured above hard wire ceiling (16384).
    let bad_budget = BakeBudgets {
        max_local_coord: 20_000,
        ..BakeBudgets::default()
    };
    assert!(matches!(
        bake_project(&sample_baker_input(), &bad_budget),
        Err(BakeError::CoordOutOfRange { limit: 16_384, .. })
    ));

    // 5. Out-of-range SIM collider returns CoordOutOfRange (not EncodeFailed).
    let mut oob_col = sample_baker_input();
    oob_col.colliders[0].a[0] = Fixed::from_int(17_000).to_bits();
    assert!(matches!(
        bake_project(&oob_col, &BakeBudgets::default()),
        Err(BakeError::CoordOutOfRange { .. })
    ));

    // 6. Non-triangle glTF primitive mode (mode: 1 = Lines) rejected fail-closed.
    let valid_glb = build_glb(&GlbSpec {
        tris: 2,
        ..Default::default()
    });
    let json_len =
        u32::from_le_bytes([valid_glb[12], valid_glb[13], valid_glb[14], valid_glb[15]]) as usize;
    let json_str = std::str::from_utf8(&valid_glb[20..20 + json_len]).expect("glb json");
    let lines_json = json_str.replace(
        r#""indices":1,"material":0}"#,
        r#""indices":1,"material":0,"mode":1}"#,
    );
    let mut lines_json_bytes = lines_json.into_bytes();
    while !lines_json_bytes.len().is_multiple_of(4) {
        lines_json_bytes.push(b' ');
    }
    let bin_part = &valid_glb[20 + json_len..];
    let total = 12 + 8 + lines_json_bytes.len() + bin_part.len();
    let mut lines_glb = Vec::with_capacity(total);
    lines_glb.extend_from_slice(b"glTF");
    lines_glb.extend_from_slice(&2u32.to_le_bytes());
    lines_glb.extend_from_slice(&(u32::try_from(total).unwrap()).to_le_bytes());
    lines_glb.extend_from_slice(&(u32::try_from(lines_json_bytes.len()).unwrap()).to_le_bytes());
    lines_glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    lines_glb.extend_from_slice(&lines_json_bytes);
    lines_glb.extend_from_slice(bin_part);

    let mut lines_in = sample_baker_input();
    lines_in.chunks.get_mut("red_rock_canyon").unwrap().meshes = vec![GlbMeshInput {
        name: "lines_mesh".to_owned(),
        class: MeshClass::Prop,
        glb_bytes: lines_glb,
        clut_bits: 4,
    }];
    assert!(matches!(
        bake_project(&lines_in, &BakeBudgets::default()),
        Err(BakeError::InvalidGltf(_))
    ));
}

#[test]
fn tier4_ratchet_trailing_bytes_bvh_dag_and_texture_descriptor_bounds() {
    let baked = bake_project(&sample_baker_input(), &BakeBudgets::default()).expect("bake");

    // 1. Appending trailing bytes + bumping header.total_size must fail closed.
    let mut trailing = baked.core_bytes.clone();
    trailing.extend_from_slice(b"SMUGGLED_TRAILING_BYTES");
    let new_len = u64::try_from(trailing.len()).unwrap();
    trailing[16..24].copy_from_slice(&new_len.to_le_bytes());
    assert!(matches!(
        LpakArchive::parse(&trailing),
        Err(LpakError::TotalSizeMismatch { .. })
    ));

    // 2. Shared-child DAG BVH DoS (node 1 and node 2 both point to left=3) must fail closed.
    let cols = sample_colliders();
    let dag_nodes = vec![
        SimBvhNode {
            min: [0; 3],
            max: [10; 3],
            left_or_first: 1,
            count: 0,
        },
        SimBvhNode {
            min: [0; 3],
            max: [10; 3],
            left_or_first: 3,
            count: 0,
        },
        SimBvhNode {
            min: [0; 3],
            max: [10; 3],
            left_or_first: 3,
            count: 0,
        },
        SimBvhNode {
            min: [0; 3],
            max: [10; 3],
            left_or_first: 0,
            count: 1,
        },
        SimBvhNode {
            min: [0; 3],
            max: [10; 3],
            left_or_first: 1,
            count: 1,
        },
    ];
    let dag_sim = encode_sim_section(1, &cols, &dag_nodes, &[], "").expect("encode dag sim");
    let (dag_lpak, _) = encode_lpak(
        PackKind::Core,
        &[SectionPayload {
            tag: SectionTag::Sim,
            compression: Compression::None,
            raw_bytes: &dag_sim,
        }],
    )
    .expect("wrap dag");
    let dag_arch = LpakArchive::parse(&dag_lpak).expect("parse dag wrapper");
    assert!(matches!(
        dag_arch.decode_sim(),
        Err(LpakError::InvalidBvhNode { .. })
    ));

    // 3. Empty BVH with non-empty colliders must fail closed.
    let empty_bvh_sim = encode_sim_section(1, &cols, &[], &[], "").expect("encode empty bvh");
    let (empty_lpak, _) = encode_lpak(
        PackKind::Core,
        &[SectionPayload {
            tag: SectionTag::Sim,
            compression: Compression::None,
            raw_bytes: &empty_bvh_sim,
        }],
    )
    .expect("wrap empty bvh");
    assert!(matches!(
        LpakArchive::parse(&empty_lpak).unwrap().decode_sim(),
        Err(LpakError::InvalidBvhNode { index: 0 })
    ));

    // 4. Inverted SimTrigger AABB (min > max) must fail closed.
    let inv_trig = SimTrigger {
        min: [100, 0, 0],
        max: [0, 100, 100],
        trigger_id: 1,
        kind: 1,
    };
    let good_leaf = [SimBvhNode {
        min: [0; 3],
        max: [10; 3],
        left_or_first: 0,
        count: 2,
    }];
    let inv_sim = encode_sim_section(1, &cols, &good_leaf, &[inv_trig], "").expect("encode inv");
    let (inv_lpak, _) = encode_lpak(
        PackKind::Core,
        &[SectionPayload {
            tag: SectionTag::Sim,
            compression: Compression::None,
            raw_bytes: &inv_sim,
        }],
    )
    .expect("wrap inv");
    assert!(matches!(
        LpakArchive::parse(&inv_lpak).unwrap().decode_sim(),
        Err(LpakError::InvalidTrigger { index: 0 })
    ));

    // 5. Crafted RENDER section with zero clut_len or 256x256 texture must fail closed.
    let bad_tex = RenderTextureDesc {
        width: 64,
        height: 64,
        clut_bits: 8,
        filter: TextureFilter::Nearest as u8,
        _pad: 0,
        clut_offset: 0,
        clut_len: 0,
        pixel_offset: 0,
        pixel_len: 64 * 64,
    };
    let bad_render = encode_render_section(&[], &[], &[], &[bad_tex], &vec![0u8; 64 * 64], 64 * 64)
        .expect("encode bad render");
    let (bad_chunk, _) = encode_lpak(
        PackKind::Chunk,
        &[SectionPayload {
            tag: SectionTag::Render,
            compression: Compression::None,
            raw_bytes: &bad_render,
        }],
    )
    .expect("wrap bad render");
    assert!(matches!(
        LpakArchive::parse(&bad_chunk).unwrap().decode_render(),
        Err(LpakError::InvalidTextureDescriptor { index: 0 })
    ));
}
