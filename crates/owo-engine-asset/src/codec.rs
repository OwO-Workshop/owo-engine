//! Cross-target `.lpak` encoder and bounded, zero-panic decoder (native + `wasm32`).

use core::mem::size_of;

use bytemuck::{Pod, bytes_of, pod_read_unaligned};
use owo_engine_sim::{SimHeader, Triangle};

use crate::budget::{DEFAULT_MAX_TEXTURE_DIM, MeshClass, TextureFilter, is_valid_local_coord_bits};
use crate::error::LpakError;
use crate::schema::{
    Compression, LPAK_MAGIC, LPAK_VERSION, LpakHeader, MAX_SECTION_RAW_BYTES, MAX_SECTIONS,
    PALETTE_BYTES, PackKind, RENDER_SECTION_VERSION, RenderMeshDesc, RenderSectionHeader,
    RenderTextureDesc, RenderVertex, SIM_SECTION_VERSION, SectionEntry, SectionTag, SimBvhNode,
    SimColliderTri, SimSectionHeader, SimTrigger,
};

/// Input section passed to [`encode_lpak`].
#[derive(Clone, Debug)]
pub struct SectionPayload<'a> {
    pub tag: SectionTag,
    pub compression: Compression,
    pub raw_bytes: &'a [u8],
}

/// Decoded `SIM` section ready to load directly into `owo-engine-sim`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedSimSection {
    pub header: SimSectionHeader,
    pub colliders: Vec<SimColliderTri>,
    pub bvh_nodes: Vec<SimBvhNode>,
    pub triggers: Vec<SimTrigger>,
    pub scripts_utf8: String,
    pub sim_hash: [u8; 32],
}

impl DecodedSimSection {
    /// Convert all baked colliders into [`owo_engine_sim::Triangle`] values.
    pub fn to_sim_triangles(&self) -> Result<Vec<Triangle>, LpakError> {
        let mut out = Vec::with_capacity(self.colliders.len());
        for &tri in &self.colliders {
            out.push(tri.to_sim_triangle()?);
        }
        Ok(out)
    }

    /// Construct a deterministic [`owo_engine_sim::SimHeader`] bound to this `SIM` section's `map_hash`.
    #[inline]
    pub fn into_sim_header(&self, world_seed: u64) -> SimHeader {
        SimHeader::new(world_seed, self.sim_hash)
    }
}

/// Decoded `RENDER` section (meshes, vertices, `u16` indices, and CLUT textures).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedRenderSection {
    pub header: RenderSectionHeader,
    pub meshes: Vec<RenderMeshDesc>,
    pub vertices: Vec<RenderVertex>,
    pub indices: Vec<u16>,
    pub textures: Vec<RenderTextureDesc>,
    pub texture_blob: Vec<u8>,
}

/// Decoded 256-entry RGBA8 base palette LUT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedPaletteSection {
    pub entries: [[u8; 4]; 256],
}

/// Validated view over an `.lpak` binary archive in memory.
#[derive(Clone, Debug)]
pub struct LpakArchive<'a> {
    bytes: &'a [u8],
    header: LpakHeader,
    sections: Vec<SectionEntry>,
}

impl<'a> LpakArchive<'a> {
    /// Parse and cryptographically verify an `.lpak` archive with strict bounds and zero panics.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, LpakError> {
        let hdr_len = size_of::<LpakHeader>();
        if bytes.len() < hdr_len {
            return Err(LpakError::TruncatedHeader {
                actual: bytes.len(),
                expected: hdr_len,
            });
        }
        let header: LpakHeader = pod_read_unaligned(&bytes[..hdr_len]);
        if header.magic != LPAK_MAGIC {
            return Err(LpakError::InvalidMagic(header.magic));
        }
        if header.version != LPAK_VERSION {
            return Err(LpakError::UnsupportedVersion(header.version));
        }
        let kind =
            PackKind::from_u16(header.kind).ok_or(LpakError::InvalidPackKind(header.kind))?;
        if header.flags != 0 {
            return Err(LpakError::NonZeroHeaderFlags(header.flags));
        }
        if header.section_count > MAX_SECTIONS {
            return Err(LpakError::TooManySections {
                count: header.section_count,
                max: MAX_SECTIONS,
            });
        }
        let actual_len = u64::try_from(bytes.len()).map_err(|_| LpakError::IntegerOverflow)?;
        if header.total_size != actual_len {
            return Err(LpakError::TotalSizeMismatch {
                header: header.total_size,
                actual: bytes.len(),
            });
        }

        let section_count =
            usize::try_from(header.section_count).map_err(|_| LpakError::IntegerOverflow)?;
        let table_bytes = section_count
            .checked_mul(size_of::<SectionEntry>())
            .ok_or(LpakError::IntegerOverflow)?;
        let table_end = hdr_len
            .checked_add(table_bytes)
            .ok_or(LpakError::IntegerOverflow)?;
        if table_end > bytes.len() {
            return Err(LpakError::SectionTableOutOfBounds);
        }

        let mut sections = Vec::with_capacity(section_count);
        let mut seen_tags: u32 = 0;
        let mut sim_hash_from_section: Option<[u8; 32]> = None;
        let mut expected_offset = table_end;
        let mut hasher = blake3::Hasher::new();
        hasher.update(&bytes[hdr_len..table_end]);

        for idx in 0..section_count {
            let entry_start = hdr_len + idx * size_of::<SectionEntry>();
            let entry: SectionEntry =
                pod_read_unaligned(&bytes[entry_start..entry_start + size_of::<SectionEntry>()]);
            let tag =
                SectionTag::from_u32(entry.tag).ok_or(LpakError::InvalidSectionTag(entry.tag))?;
            let tag_bit = 1u32 << entry.tag;
            if seen_tags & tag_bit != 0 {
                if tag == SectionTag::Sim {
                    return Err(LpakError::CoreDuplicateSimSection);
                }
                return Err(LpakError::DuplicateSectionTag(entry.tag));
            }
            seen_tags |= tag_bit;

            let _comp = Compression::from_u32(entry.compression)
                .ok_or(LpakError::InvalidCompression(entry.compression))?;
            if entry.raw_size > MAX_SECTION_RAW_BYTES {
                return Err(LpakError::SectionRawSizeExceeded {
                    index: idx,
                    raw_size: entry.raw_size,
                    max: MAX_SECTION_RAW_BYTES,
                });
            }
            let offset = usize::try_from(entry.offset)
                .map_err(|_| LpakError::SectionOutOfBounds { index: idx })?;
            let stored_size = usize::try_from(entry.stored_size)
                .map_err(|_| LpakError::SectionOutOfBounds { index: idx })?;
            let end = offset
                .checked_add(stored_size)
                .ok_or(LpakError::SectionOutOfBounds { index: idx })?;
            // Require strictly contiguous, non-overlapping sections covering the exact file.
            if offset != expected_offset || end > bytes.len() {
                return Err(LpakError::SectionOutOfBounds { index: idx });
            }
            expected_offset = end;

            if tag == SectionTag::Sim {
                sim_hash_from_section = Some(entry.blake3);
            }

            hasher.update(&bytes[offset..end]);
            sections.push(entry);
        }

        if expected_offset != bytes.len() {
            return Err(LpakError::TotalSizeMismatch {
                header: header.total_size,
                actual: bytes.len(),
            });
        }

        let computed_content_hash = *hasher.finalize().as_bytes();
        if computed_content_hash != header.content_hash {
            return Err(LpakError::ContentHashMismatch);
        }

        match kind {
            PackKind::Core => {
                let sim_hash = sim_hash_from_section.ok_or(LpakError::CoreMissingSimSection)?;
                if header.sim_hash != sim_hash {
                    return Err(LpakError::SimHashMismatch);
                }
            }
            PackKind::Chunk => {
                if sim_hash_from_section.is_some() {
                    return Err(LpakError::ChunkContainsSimSection);
                }
                if header.sim_hash != [0u8; 32] {
                    return Err(LpakError::SimHashMismatch);
                }
            }
        }

        Ok(Self {
            bytes,
            header,
            sections,
        })
    }

    #[inline]
    pub const fn header(&self) -> &LpakHeader {
        &self.header
    }

    #[inline]
    pub fn pack_kind(&self) -> PackKind {
        // Validated in `parse`.
        PackKind::from_u16(self.header.kind).unwrap_or(PackKind::Core)
    }

    #[inline]
    pub fn sections(&self) -> &[SectionEntry] {
        &self.sections
    }

    /// Canonical `chunk_<hex_blake3>.lpak` filename for `Chunk` packs (or `core.lpak` for `Core`).
    pub fn canonical_filename(&self) -> String {
        match self.pack_kind() {
            PackKind::Core => "core.lpak".to_owned(),
            PackKind::Chunk => chunk_filename(&self.header.content_hash),
        }
    }

    /// Decompress and hash-verify the first section matching `tag`, if present.
    pub fn read_section_bytes(&self, tag: SectionTag) -> Result<Option<Vec<u8>>, LpakError> {
        let Some((idx, entry)) = self
            .sections
            .iter()
            .enumerate()
            .find(|(_, s)| s.tag == tag.to_u32())
        else {
            return Ok(None);
        };
        let offset = usize::try_from(entry.offset)
            .map_err(|_| LpakError::SectionOutOfBounds { index: idx })?;
        let stored_size = usize::try_from(entry.stored_size)
            .map_err(|_| LpakError::SectionOutOfBounds { index: idx })?;
        let raw_size = usize::try_from(entry.raw_size)
            .map_err(|_| LpakError::SectionOutOfBounds { index: idx })?;
        let stored = self
            .bytes
            .get(offset..offset + stored_size)
            .ok_or(LpakError::SectionOutOfBounds { index: idx })?;

        let raw = match Compression::from_u32(entry.compression) {
            Some(Compression::None) => {
                if stored.len() != raw_size {
                    return Err(LpakError::DecompressFailed { index: idx });
                }
                stored.to_vec()
            }
            Some(Compression::Lz4) => {
                let decoded = lz4_flex::block::decompress(stored, raw_size)
                    .map_err(|_| LpakError::DecompressFailed { index: idx })?;
                if decoded.len() != raw_size {
                    return Err(LpakError::DecompressFailed { index: idx });
                }
                decoded
            }
            None => return Err(LpakError::InvalidCompression(entry.compression)),
        };

        let digest = *blake3::hash(&raw).as_bytes();
        if digest != entry.blake3 {
            return Err(LpakError::SectionHashMismatch { index: idx });
        }
        Ok(Some(raw))
    }

    /// Decode and validate the `SIM` section (only present in `Core` packs).
    pub fn decode_sim(&self) -> Result<DecodedSimSection, LpakError> {
        let raw = self
            .read_section_bytes(SectionTag::Sim)?
            .ok_or(LpakError::CoreMissingSimSection)?;
        let mut cursor = Cursor::new(&raw, "SIM");
        let header: SimSectionHeader = cursor.read_pod()?;
        if header.version != SIM_SECTION_VERSION {
            return Err(LpakError::InvalidSectionVersion {
                section: "SIM",
                version: header.version,
            });
        }
        if header.reserved != 0 {
            return Err(LpakError::NonZeroPadding { section: "SIM" });
        }

        let colliders: Vec<SimColliderTri> = cursor.read_pod_vec(header.collider_count)?;
        for &tri in &colliders {
            let _ = tri.to_sim_triangle()?;
        }

        let bvh_nodes: Vec<SimBvhNode> = cursor.read_pod_vec(header.bvh_node_count)?;
        validate_bvh(&bvh_nodes, colliders.len())?;

        let triggers: Vec<SimTrigger> = cursor.read_pod_vec(header.trigger_count)?;
        for (i, t) in triggers.iter().enumerate() {
            for axis in 0..3 {
                if !is_valid_local_coord_bits(t.min[axis]) {
                    return Err(LpakError::InvalidCoordOutOfRange {
                        raw_bits: t.min[axis],
                    });
                }
                if !is_valid_local_coord_bits(t.max[axis]) {
                    return Err(LpakError::InvalidCoordOutOfRange {
                        raw_bits: t.max[axis],
                    });
                }
                if t.min[axis] > t.max[axis] {
                    return Err(LpakError::InvalidTrigger { index: i });
                }
            }
        }

        let script_len =
            usize::try_from(header.script_bytes).map_err(|_| LpakError::IntegerOverflow)?;
        let script_slice = cursor.read_bytes(script_len)?;
        if !cursor.is_eof() {
            return Err(LpakError::TruncatedSection { section: "SIM" });
        }
        let scripts_utf8 =
            String::from_utf8(script_slice.to_vec()).map_err(|_| LpakError::InvalidUtf8Scripts)?;

        Ok(DecodedSimSection {
            header,
            colliders,
            bvh_nodes,
            triggers,
            scripts_utf8,
            sim_hash: self.header.sim_hash,
        })
    }

    /// Decode and validate the `RENDER` section if present.
    pub fn decode_render(&self) -> Result<Option<DecodedRenderSection>, LpakError> {
        let Some(raw) = self.read_section_bytes(SectionTag::Render)? else {
            return Ok(None);
        };
        let mut cursor = Cursor::new(&raw, "RENDER");
        let header: RenderSectionHeader = cursor.read_pod()?;
        if header.version != RENDER_SECTION_VERSION {
            return Err(LpakError::InvalidSectionVersion {
                section: "RENDER",
                version: header.version,
            });
        }

        let meshes: Vec<RenderMeshDesc> = cursor.read_pod_vec(header.mesh_count)?;
        let vertices: Vec<RenderVertex> = cursor.read_pod_vec(header.vertex_count)?;
        let indices: Vec<u16> = cursor.read_pod_vec(header.index_count)?;
        // Align cursor to 4 bytes after u16 index array when index_count is odd.
        if header.index_count % 2 == 1 {
            let pad = cursor.read_bytes(2)?;
            if pad != [0, 0] {
                return Err(LpakError::NonZeroPadding { section: "RENDER" });
            }
        }
        let textures: Vec<RenderTextureDesc> = cursor.read_pod_vec(header.texture_count)?;
        let texture_blob = cursor.read_remaining().to_vec();

        for (i, m) in meshes.iter().enumerate() {
            if MeshClass::from_u16(m.mesh_class).is_none() {
                return Err(LpakError::InvalidMeshDescriptor { index: i });
            }
            let v_end = m
                .vertex_offset
                .checked_add(m.vertex_count)
                .ok_or(LpakError::InvalidMeshDescriptor { index: i })?;
            let i_end = m
                .index_offset
                .checked_add(m.index_count)
                .ok_or(LpakError::InvalidMeshDescriptor { index: i })?;
            if v_end > header.vertex_count || i_end > header.index_count || m.index_count % 3 != 0 {
                return Err(LpakError::InvalidMeshDescriptor { index: i });
            }
            if m.texture_index != u16::MAX && u32::from(m.texture_index) >= header.texture_count {
                return Err(LpakError::InvalidMeshDescriptor { index: i });
            }
            let i_start = usize::try_from(m.index_offset)
                .map_err(|_| LpakError::InvalidMeshDescriptor { index: i })?;
            let i_end_u = usize::try_from(i_end)
                .map_err(|_| LpakError::InvalidMeshDescriptor { index: i })?;
            for &idx in &indices[i_start..i_end_u] {
                if u32::from(idx) >= m.vertex_count {
                    return Err(LpakError::InvalidMeshDescriptor { index: i });
                }
            }
        }

        for v in &vertices {
            for &c in &v.pos {
                if !is_valid_local_coord_bits(c) {
                    return Err(LpakError::InvalidCoordOutOfRange { raw_bits: c });
                }
            }
        }

        for (i, t) in textures.iter().enumerate() {
            if t._pad != 0 {
                return Err(LpakError::NonZeroPadding { section: "RENDER" });
            }
            if t.width == 0
                || t.height == 0
                || t.width > DEFAULT_MAX_TEXTURE_DIM
                || t.height > DEFAULT_MAX_TEXTURE_DIM
                || !t.width.is_power_of_two()
                || !t.height.is_power_of_two()
                || (t.clut_bits != 4 && t.clut_bits != 8)
                || t.filter != TextureFilter::Nearest as u8
            {
                return Err(LpakError::InvalidTextureDescriptor { index: i });
            }
            let expected_clut_len = (1u32 << t.clut_bits) * 4;
            let texels = u32::from(t.width) * u32::from(t.height);
            let expected_pixel_len = if t.clut_bits == 4 {
                texels.div_ceil(2)
            } else {
                texels
            };
            if t.clut_len != expected_clut_len || t.pixel_len != expected_pixel_len {
                return Err(LpakError::InvalidTextureDescriptor { index: i });
            }
            let c_end = t
                .clut_offset
                .checked_add(t.clut_len)
                .ok_or(LpakError::InvalidTextureDescriptor { index: i })?;
            let p_end = t
                .pixel_offset
                .checked_add(t.pixel_len)
                .ok_or(LpakError::InvalidTextureDescriptor { index: i })?;
            let blob_len = u32::try_from(texture_blob.len())
                .map_err(|_| LpakError::InvalidTextureDescriptor { index: i })?;
            if c_end > blob_len || p_end > blob_len {
                return Err(LpakError::InvalidTextureDescriptor { index: i });
            }
        }

        Ok(Some(DecodedRenderSection {
            header,
            meshes,
            vertices,
            indices,
            textures,
            texture_blob,
        }))
    }

    /// Decode and validate the 256-entry RGBA8 `PALETTE` section if present.
    pub fn decode_palette(&self) -> Result<Option<DecodedPaletteSection>, LpakError> {
        let Some(raw) = self.read_section_bytes(SectionTag::Palette)? else {
            return Ok(None);
        };
        if raw.len() != PALETTE_BYTES {
            return Err(LpakError::TruncatedSection { section: "PALETTE" });
        }
        let mut entries = [[0u8; 4]; 256];
        for (dst, &src) in entries.iter_mut().zip(raw.as_chunks::<4>().0) {
            *dst = src;
        }
        Ok(Some(DecodedPaletteSection { entries }))
    }
}

fn validate_bvh(nodes: &[SimBvhNode], collider_count: usize) -> Result<(), LpakError> {
    if collider_count > 0 && nodes.is_empty() {
        return Err(LpakError::InvalidBvhNode { index: 0 });
    }
    let n = nodes.len();
    // Enforce strict binary tree (each non-root node has in-degree == 1) to prevent DAG DoS.
    let mut referenced = vec![false; n];
    if n > 0 {
        referenced[0] = true;
    }
    for (i, node) in nodes.iter().enumerate() {
        for axis in 0..3 {
            if !is_valid_local_coord_bits(node.min[axis]) {
                return Err(LpakError::InvalidCoordOutOfRange {
                    raw_bits: node.min[axis],
                });
            }
            if !is_valid_local_coord_bits(node.max[axis]) {
                return Err(LpakError::InvalidCoordOutOfRange {
                    raw_bits: node.max[axis],
                });
            }
            if node.min[axis] > node.max[axis] {
                return Err(LpakError::InvalidBvhNode { index: i });
            }
        }
        if node.count > 0 {
            let start = usize::try_from(node.left_or_first)
                .map_err(|_| LpakError::InvalidBvhNode { index: i })?;
            let cnt =
                usize::try_from(node.count).map_err(|_| LpakError::InvalidBvhNode { index: i })?;
            let end = start
                .checked_add(cnt)
                .ok_or(LpakError::InvalidBvhNode { index: i })?;
            if end > collider_count {
                return Err(LpakError::InvalidBvhNode { index: i });
            }
        } else {
            let left = usize::try_from(node.left_or_first)
                .map_err(|_| LpakError::InvalidBvhNode { index: i })?;
            let right = left
                .checked_add(1)
                .ok_or(LpakError::InvalidBvhNode { index: i })?;
            if left <= i || right >= n || referenced[left] || referenced[right] {
                return Err(LpakError::InvalidBvhNode { index: i });
            }
            referenced[left] = true;
            referenced[right] = true;
        }
    }
    if let Some(unreferenced) = referenced.iter().position(|&v| !v) {
        return Err(LpakError::InvalidBvhNode {
            index: unreferenced,
        });
    }
    Ok(())
}

/// Format a `blake3` digest as the canonical `chunk_<64-hex>.lpak` filename.
pub fn chunk_filename(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity("chunk_".len() + 64 + ".lpak".len());
    out.push_str("chunk_");
    for &b in digest {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out.push_str(".lpak");
    out
}

/// Serialize a canonical uncompressed `SIM` section payload (zero-float, deterministic).
pub fn encode_sim_section(
    world_seed: u64,
    colliders: &[SimColliderTri],
    bvh_nodes: &[SimBvhNode],
    triggers: &[SimTrigger],
    scripts_utf8: &str,
) -> Result<Vec<u8>, LpakError> {
    let header = SimSectionHeader {
        version: SIM_SECTION_VERSION,
        collider_count: u32::try_from(colliders.len()).map_err(|_| LpakError::IntegerOverflow)?,
        bvh_node_count: u32::try_from(bvh_nodes.len()).map_err(|_| LpakError::IntegerOverflow)?,
        trigger_count: u32::try_from(triggers.len()).map_err(|_| LpakError::IntegerOverflow)?,
        script_bytes: u32::try_from(scripts_utf8.len()).map_err(|_| LpakError::IntegerOverflow)?,
        reserved: 0,
        world_seed,
    };
    let mut out = Vec::new();
    out.extend_from_slice(bytes_of(&header));
    for tri in colliders {
        out.extend_from_slice(bytes_of(tri));
    }
    for node in bvh_nodes {
        out.extend_from_slice(bytes_of(node));
    }
    for trig in triggers {
        out.extend_from_slice(bytes_of(trig));
    }
    out.extend_from_slice(scripts_utf8.as_bytes());
    Ok(out)
}

/// Serialize a canonical uncompressed `RENDER` section payload.
pub fn encode_render_section(
    meshes: &[RenderMeshDesc],
    vertices: &[RenderVertex],
    indices: &[u16],
    textures: &[RenderTextureDesc],
    texture_blob: &[u8],
    total_vram_bytes: u32,
) -> Result<Vec<u8>, LpakError> {
    let header = RenderSectionHeader {
        version: RENDER_SECTION_VERSION,
        mesh_count: u32::try_from(meshes.len()).map_err(|_| LpakError::IntegerOverflow)?,
        vertex_count: u32::try_from(vertices.len()).map_err(|_| LpakError::IntegerOverflow)?,
        index_count: u32::try_from(indices.len()).map_err(|_| LpakError::IntegerOverflow)?,
        texture_count: u32::try_from(textures.len()).map_err(|_| LpakError::IntegerOverflow)?,
        total_vram_bytes,
    };
    let mut out = Vec::new();
    out.extend_from_slice(bytes_of(&header));
    for m in meshes {
        out.extend_from_slice(bytes_of(m));
    }
    for v in vertices {
        out.extend_from_slice(bytes_of(v));
    }
    for idx in indices {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    if indices.len() % 2 == 1 {
        out.extend_from_slice(&[0u8; 2]);
    }
    for t in textures {
        out.extend_from_slice(bytes_of(t));
    }
    out.extend_from_slice(texture_blob);
    Ok(out)
}

/// Serialize a canonical 256-entry RGBA8 `PALETTE` section payload (`1024` bytes).
pub fn encode_palette_section(entries: &[[u8; 4]; 256]) -> Vec<u8> {
    let mut out = Vec::with_capacity(PALETTE_BYTES);
    for rgba in entries {
        out.extend_from_slice(rgba);
    }
    out
}

/// Encode a canonical, byte-reproducible `.lpak` archive enforcing the `SIM`/`RENDER` split.
pub fn encode_lpak(
    kind: PackKind,
    sections: &[SectionPayload<'_>],
) -> Result<(Vec<u8>, LpakHeader), LpakError> {
    let section_count = u32::try_from(sections.len()).map_err(|_| LpakError::IntegerOverflow)?;
    if section_count > MAX_SECTIONS {
        return Err(LpakError::TooManySections {
            count: section_count,
            max: MAX_SECTIONS,
        });
    }

    // Sort sections canonically by SectionTag so output is byte-reproducible regardless of input order.
    let mut ordered: Vec<&SectionPayload<'_>> = sections.iter().collect();
    ordered.sort_by_key(|s| s.tag);

    let mut seen_tags: u32 = 0;
    let mut sim_hash: Option<[u8; 32]> = None;
    let mut entries = Vec::with_capacity(ordered.len());
    let mut payloads = Vec::with_capacity(ordered.len());

    let hdr_len = size_of::<LpakHeader>();
    let table_len = ordered
        .len()
        .checked_mul(size_of::<SectionEntry>())
        .ok_or(LpakError::IntegerOverflow)?;
    let mut cursor_offset = hdr_len
        .checked_add(table_len)
        .ok_or(LpakError::IntegerOverflow)?;

    for s in ordered {
        let tag_bit = 1u32 << s.tag.to_u32();
        if seen_tags & tag_bit != 0 {
            if s.tag == SectionTag::Sim {
                return Err(LpakError::CoreDuplicateSimSection);
            }
            return Err(LpakError::DuplicateSectionTag(s.tag.to_u32()));
        }
        seen_tags |= tag_bit;

        let raw_size = u64::try_from(s.raw_bytes.len()).map_err(|_| LpakError::IntegerOverflow)?;
        if raw_size > MAX_SECTION_RAW_BYTES {
            return Err(LpakError::SectionRawSizeExceeded {
                index: entries.len(),
                raw_size,
                max: MAX_SECTION_RAW_BYTES,
            });
        }
        let digest = *blake3::hash(s.raw_bytes).as_bytes();
        if s.tag == SectionTag::Sim {
            if kind == PackKind::Chunk {
                return Err(LpakError::ChunkContainsSimSection);
            }
            sim_hash = Some(digest);
        }

        let stored = match s.compression {
            Compression::None => s.raw_bytes.to_vec(),
            Compression::Lz4 => lz4_flex::block::compress(s.raw_bytes),
        };
        let stored_size = u64::try_from(stored.len()).map_err(|_| LpakError::IntegerOverflow)?;
        let offset_u64 = u64::try_from(cursor_offset).map_err(|_| LpakError::IntegerOverflow)?;
        cursor_offset = cursor_offset
            .checked_add(stored.len())
            .ok_or(LpakError::IntegerOverflow)?;

        entries.push(SectionEntry {
            tag: s.tag.to_u32(),
            compression: s.compression.to_u32(),
            offset: offset_u64,
            stored_size,
            raw_size,
            blake3: digest,
        });
        payloads.push(stored);
    }

    let final_sim_hash = match kind {
        PackKind::Core => sim_hash.ok_or(LpakError::CoreMissingSimSection)?,
        PackKind::Chunk => [0u8; 32],
    };

    let mut hasher = blake3::Hasher::new();
    for entry in &entries {
        hasher.update(bytes_of(entry));
    }
    for payload in &payloads {
        hasher.update(payload);
    }
    let content_hash = *hasher.finalize().as_bytes();

    let total_size = u64::try_from(cursor_offset).map_err(|_| LpakError::IntegerOverflow)?;
    let header = LpakHeader {
        magic: LPAK_MAGIC,
        version: LPAK_VERSION,
        kind: kind.to_u16(),
        flags: 0,
        section_count,
        total_size,
        sim_hash: final_sim_hash,
        content_hash,
    };

    let mut out = Vec::with_capacity(cursor_offset);
    out.extend_from_slice(bytes_of(&header));
    for entry in &entries {
        out.extend_from_slice(bytes_of(entry));
    }
    for payload in &payloads {
        out.extend_from_slice(payload);
    }
    Ok((out, header))
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    section: &'static str,
}

impl<'a> Cursor<'a> {
    const fn new(bytes: &'a [u8], section: &'static str) -> Self {
        Self {
            bytes,
            pos: 0,
            section,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos == self.bytes.len()
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], LpakError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(LpakError::IntegerOverflow)?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(LpakError::TruncatedSection {
                section: self.section,
            })?;
        self.pos = end;
        Ok(slice)
    }

    fn read_remaining(&mut self) -> &'a [u8] {
        let slice = &self.bytes[self.pos..];
        self.pos = self.bytes.len();
        slice
    }

    fn read_pod<T: Pod>(&mut self) -> Result<T, LpakError> {
        let slice = self.read_bytes(size_of::<T>())?;
        Ok(pod_read_unaligned(slice))
    }

    fn read_pod_vec<T: Pod>(&mut self, count: u32) -> Result<Vec<T>, LpakError> {
        let count_usize = usize::try_from(count).map_err(|_| LpakError::IntegerOverflow)?;
        let total_bytes = count_usize
            .checked_mul(size_of::<T>())
            .ok_or(LpakError::IntegerOverflow)?;
        let slice = self.read_bytes(total_bytes)?;
        let elem_size = size_of::<T>();
        let mut out = Vec::with_capacity(count_usize);
        for i in 0..count_usize {
            let start = i * elem_size;
            out.push(pod_read_unaligned(&slice[start..start + elem_size]));
        }
        Ok(out)
    }
}
