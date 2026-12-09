//! Unified 1 Mega-Buffer holding 12-byte and 8-byte integer vertex meshes plus `u16` indices.
//!
//! All submeshes share one GPU vertex buffer and one GPU `u16` index buffer so the
//! renderer binds buffers once per pass and stays well under the `< 50` draw-call budget.

use owo_engine_asset::DecodedRenderSection;

use crate::error::RenderError;
use crate::palette::PaletteLut;
use crate::vertex::{DEFAULT_QUANT_SCALE, PackedVertex8, PackedVertex12};

/// Default Mega-Buffer vertex capacity (`4 MiB`).
pub const DEFAULT_MEGA_VERTEX_CAPACITY_BYTES: usize = 4 * 1024 * 1024;
/// Default Mega-Buffer `u16` index capacity (`262,144` indices = `512 KiB`).
pub const DEFAULT_MEGA_INDEX_CAPACITY: usize = 262_144;

/// Packed integer vertex format stored for a submesh slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VertexLayoutKind {
    /// 12-byte vertex ([`PackedVertex12`]).
    Packed12,
    /// 8-byte vertex ([`PackedVertex8`]).
    Packed8,
}

/// Opaque handle to a submesh stored in [`MegaBuffer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MeshHandle(pub u32);

/// Byte/index slice descriptor for a single submesh inside [`MegaBuffer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubmeshSlice {
    pub vertex_byte_offset: u64,
    pub vertex_count: u32,
    pub index_offset: u32,
    pub index_count: u32,
    pub layout: VertexLayoutKind,
    pub quant_scale: f32,
}

/// CPU-staged + GPU-synced single Mega-Buffer (1 vertex buffer + 1 `u16` index buffer).
pub struct MegaBuffer {
    vertex_capacity_bytes: usize,
    index_capacity: usize,
    vertex_bytes: Vec<u8>,
    indices: Vec<u16>,
    slices: Vec<SubmeshSlice>,
    generation: u64,
    dirty: bool,
    gpu_vertex_buffer: Option<wgpu::Buffer>,
    gpu_index_buffer: Option<wgpu::Buffer>,
}

impl MegaBuffer {
    /// Create a CPU-staged Mega-Buffer with bounded capacities.
    pub fn new(vertex_capacity_bytes: usize, index_capacity: usize) -> Self {
        let aligned_vertex_cap = vertex_capacity_bytes.max(12) & !3;
        Self {
            vertex_capacity_bytes: aligned_vertex_cap,
            index_capacity: index_capacity.max(4),
            vertex_bytes: Vec::new(),
            indices: Vec::new(),
            slices: Vec::new(),
            generation: 0,
            dirty: true,
            gpu_vertex_buffer: None,
            gpu_index_buffer: None,
        }
    }

    /// Create a Mega-Buffer with default PS1/N64 capacities (`4 MiB` verts, `262k` `u16` indices).
    pub fn with_default_capacities() -> Self {
        Self::new(
            DEFAULT_MEGA_VERTEX_CAPACITY_BYTES,
            DEFAULT_MEGA_INDEX_CAPACITY,
        )
    }

    /// Allocate backing GPU buffers (`1` vertex buffer + `1` index buffer) on `device`.
    pub fn allocate_gpu(&mut self, device: &wgpu::Device) {
        let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("owo-mega-vertex-buffer"),
            size: self.vertex_capacity_bytes as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // Pad index buffer size to 4-byte multiple for COPY_DST alignment.
        let index_byte_size = ((self.index_capacity * 2) + 3) & !3;
        let index_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("owo-mega-index-buffer"),
            size: index_byte_size as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.gpu_vertex_buffer = Some(vertex_buf);
        self.gpu_index_buffer = Some(index_buf);
        self.dirty = true;
    }

    /// Upload dirty vertex/index bytes into the single GPU Mega-Buffer.
    pub fn sync_to_gpu(&mut self, queue: &wgpu::Queue) {
        if !self.dirty {
            return;
        }
        if let Some(vb) = &self.gpu_vertex_buffer
            && !self.vertex_bytes.is_empty()
        {
            queue.write_buffer(vb, 0, &self.vertex_bytes);
        }
        if let Some(ib) = &self.gpu_index_buffer
            && !self.indices.is_empty()
        {
            let raw: &[u8] = bytemuck::cast_slice(&self.indices);
            if raw.len().is_multiple_of(4) {
                queue.write_buffer(ib, 0, raw);
            } else {
                let mut padded = Vec::with_capacity(raw.len() + 2);
                padded.extend_from_slice(raw);
                padded.extend_from_slice(&[0u8, 0u8]);
                queue.write_buffer(ib, 0, &padded);
            }
        }
        self.dirty = false;
    }

    /// Clear all staged submeshes and advance the generation counter (safe for rapid mesh swaps).
    pub fn clear(&mut self) {
        self.vertex_bytes.clear();
        self.indices.clear();
        self.slices.clear();
        self.generation = self.generation.wrapping_add(1);
        self.dirty = true;
    }

    /// Append a 12-byte packed integer vertex submesh into the Mega-Buffer.
    pub fn push_mesh_12(
        &mut self,
        vertices: &[PackedVertex12],
        indices: &[u16],
        quant_scale: f32,
    ) -> Result<MeshHandle, RenderError> {
        self.push_raw(
            bytemuck::cast_slice(vertices),
            vertices.len(),
            indices,
            VertexLayoutKind::Packed12,
            quant_scale,
        )
    }

    /// Append an 8-byte packed integer vertex submesh into the Mega-Buffer.
    pub fn push_mesh_8(
        &mut self,
        vertices: &[PackedVertex8],
        indices: &[u16],
        quant_scale: f32,
    ) -> Result<MeshHandle, RenderError> {
        self.push_raw(
            bytemuck::cast_slice(vertices),
            vertices.len(),
            indices,
            VertexLayoutKind::Packed8,
            quant_scale,
        )
    }

    /// Pack and append every submesh from an `.lpak` [`DecodedRenderSection`] using `palette`.
    pub fn push_lpak_render_section(
        &mut self,
        section: &DecodedRenderSection,
        palette: &PaletteLut,
        layout: VertexLayoutKind,
        quant_scale: f32,
    ) -> Result<Vec<MeshHandle>, RenderError> {
        let mut handles = Vec::with_capacity(section.meshes.len());
        for desc in &section.meshes {
            let v_start = desc.vertex_offset as usize;
            let v_end = v_start.saturating_add(desc.vertex_count as usize);
            let i_start = desc.index_offset as usize;
            let i_end = i_start.saturating_add(desc.index_count as usize);
            let verts = section.vertices.get(v_start..v_end).unwrap_or(&[]);
            let inds = section.indices.get(i_start..i_end).unwrap_or(&[]);

            let handle = match layout {
                VertexLayoutKind::Packed12 => {
                    let packed: Vec<PackedVertex12> = verts
                        .iter()
                        .map(|v| {
                            let idx = palette.nearest_index(v.color_rgba);
                            PackedVertex12::from_render_vertex(v, quant_scale, idx, 0)
                        })
                        .collect();
                    self.push_mesh_12(&packed, inds, quant_scale)?
                }
                VertexLayoutKind::Packed8 => {
                    let packed: Vec<PackedVertex8> = verts
                        .iter()
                        .map(|v| {
                            let idx = palette.nearest_index(v.color_rgba);
                            PackedVertex8::from_render_vertex(v, quant_scale, idx)
                        })
                        .collect();
                    self.push_mesh_8(&packed, inds, quant_scale)?
                }
            };
            handles.push(handle);
        }
        Ok(handles)
    }

    fn push_raw(
        &mut self,
        bytes: &[u8],
        vertex_count: usize,
        indices: &[u16],
        layout: VertexLayoutKind,
        quant_scale: f32,
    ) -> Result<MeshHandle, RenderError> {
        if !quant_scale.is_finite() || quant_scale <= 0.0 {
            return Err(RenderError::InvalidQuantScale);
        }
        let avail_v = self
            .vertex_capacity_bytes
            .saturating_sub(self.vertex_bytes.len());
        let avail_i = self.index_capacity.saturating_sub(self.indices.len());
        if bytes.len() > avail_v || indices.len() > avail_i {
            return Err(RenderError::MegaBufferFull {
                requested_vertex_bytes: bytes.len(),
                available_vertex_bytes: avail_v,
                requested_indices: indices.len(),
                available_indices: avail_i,
            });
        }
        // Clamp any out-of-range vertex index cleanly so untrusted/fuzzed meshes cannot OOB.
        let safe_max_idx = vertex_count.saturating_sub(1).min(u16::MAX as usize) as u16;
        let vertex_byte_offset = self.vertex_bytes.len() as u64;
        let index_offset = self.indices.len() as u32;

        self.vertex_bytes.extend_from_slice(bytes);
        if vertex_count == 0 {
            // Do not emit drawable indices when there are zero vertices.
        } else {
            self.indices
                .extend(indices.iter().map(|&idx| idx.min(safe_max_idx)));
        }
        let stored_index_count = if vertex_count == 0 { 0 } else { indices.len() };

        let handle = MeshHandle(self.slices.len() as u32);
        self.slices.push(SubmeshSlice {
            vertex_byte_offset,
            vertex_count: vertex_count as u32,
            index_offset,
            index_count: stored_index_count as u32,
            layout,
            quant_scale,
        });
        self.generation = self.generation.wrapping_add(1);
        self.dirty = true;
        Ok(handle)
    }

    /// Look up a registered submesh slice.
    #[inline]
    pub fn get(&self, handle: MeshHandle) -> Option<SubmeshSlice> {
        self.slices.get(handle.0 as usize).copied()
    }

    /// Number of registered submeshes.
    #[inline]
    pub fn mesh_count(&self) -> usize {
        self.slices.len()
    }

    /// Total vertex bytes currently staged.
    #[inline]
    pub fn used_vertex_bytes(&self) -> usize {
        self.vertex_bytes.len()
    }

    /// Total `u16` indices currently staged.
    #[inline]
    pub fn used_indices(&self) -> usize {
        self.indices.len()
    }

    /// Monotonic generation counter incremented on every mutation or clear.
    #[inline]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Access the single GPU vertex buffer (after [`Self::allocate_gpu`]).
    #[inline]
    pub fn gpu_vertex_buffer(&self) -> Option<&wgpu::Buffer> {
        self.gpu_vertex_buffer.as_ref()
    }

    /// Access the single GPU `u16` index buffer (after [`Self::allocate_gpu`]).
    #[inline]
    pub fn gpu_index_buffer(&self) -> Option<&wgpu::Buffer> {
        self.gpu_index_buffer.as_ref()
    }

    /// Build a unit cube mesh (`[-0.5, 0.5]^3`) using [`PackedVertex12`] for quick scene tests.
    pub fn push_unit_cube_12(&mut self, palette_idx: u8) -> Result<MeshHandle, RenderError> {
        let (verts, inds) = unit_cube_vertices_12(palette_idx, DEFAULT_QUANT_SCALE);
        self.push_mesh_12(&verts, &inds, DEFAULT_QUANT_SCALE)
    }

    /// Build a unit cube mesh (`[-0.5, 0.5]^3`) using [`PackedVertex8`] for quick scene tests.
    pub fn push_unit_cube_8(&mut self, palette_idx: u8) -> Result<MeshHandle, RenderError> {
        let (verts, inds) = unit_cube_vertices_8(palette_idx, DEFAULT_QUANT_SCALE);
        self.push_mesh_8(&verts, &inds, DEFAULT_QUANT_SCALE)
    }
}

fn unit_cube_faces() -> [([[f32; 3]; 4], [f32; 3]); 6] {
    [
        (
            [
                [-0.5, -0.5, 0.5],
                [0.5, -0.5, 0.5],
                [0.5, 0.5, 0.5],
                [-0.5, 0.5, 0.5],
            ],
            [0.0, 0.0, 1.0],
        ),
        (
            [
                [0.5, -0.5, -0.5],
                [-0.5, -0.5, -0.5],
                [-0.5, 0.5, -0.5],
                [0.5, 0.5, -0.5],
            ],
            [0.0, 0.0, -1.0],
        ),
        (
            [
                [-0.5, 0.5, 0.5],
                [0.5, 0.5, 0.5],
                [0.5, 0.5, -0.5],
                [-0.5, 0.5, -0.5],
            ],
            [0.0, 1.0, 0.0],
        ),
        (
            [
                [-0.5, -0.5, -0.5],
                [0.5, -0.5, -0.5],
                [0.5, -0.5, 0.5],
                [-0.5, -0.5, 0.5],
            ],
            [0.0, -1.0, 0.0],
        ),
        (
            [
                [0.5, -0.5, 0.5],
                [0.5, -0.5, -0.5],
                [0.5, 0.5, -0.5],
                [0.5, 0.5, 0.5],
            ],
            [1.0, 0.0, 0.0],
        ),
        (
            [
                [-0.5, -0.5, -0.5],
                [-0.5, -0.5, 0.5],
                [-0.5, 0.5, 0.5],
                [-0.5, 0.5, -0.5],
            ],
            [-1.0, 0.0, 0.0],
        ),
    ]
}

fn unit_cube_vertices_12(palette_idx: u8, quant_scale: f32) -> (Vec<PackedVertex12>, Vec<u16>) {
    let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let mut verts = Vec::with_capacity(24);
    let mut inds = Vec::with_capacity(36);
    for (face_i, (corners, normal)) in unit_cube_faces().into_iter().enumerate() {
        let base = (face_i * 4) as u16;
        for (c, uv) in corners.into_iter().zip(uvs) {
            verts.push(PackedVertex12::pack(
                c,
                normal,
                uv,
                palette_idx,
                0,
                quant_scale,
            ));
        }
        inds.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    (verts, inds)
}

fn unit_cube_vertices_8(palette_idx: u8, quant_scale: f32) -> (Vec<PackedVertex8>, Vec<u16>) {
    let mut verts = Vec::with_capacity(24);
    let mut inds = Vec::with_capacity(36);
    for (face_i, (corners, normal)) in unit_cube_faces().into_iter().enumerate() {
        let base = (face_i * 4) as u16;
        for c in corners {
            verts.push(PackedVertex8::pack(c, normal, palette_idx, quant_scale));
        }
        inds.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    (verts, inds)
}
