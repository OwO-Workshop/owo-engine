//! 12-byte and 8-byte packed integer vertex layouts for the unified Mega-Buffer.
//!
//! Both layouts are 4-byte aligned (`12B = 3 x u32`, `8B = 2 x u32`), enabling
//! zero-padding `Uint32x3` / `Uint32x2` vertex fetches across Metal, Vulkan, and WebGPU
//! from a single shared Mega-Buffer.

use bytemuck::{Pod, Zeroable};
use owo_engine_asset::RenderVertex;

use crate::rebase::FIXED_16_SCALE_F64;

/// Default vertex position quantization step (`1 / 256` m = ~3.9 mm, covering `±128 m` local).
pub const DEFAULT_QUANT_SCALE: f32 = 1.0 / 256.0;

/// Compact 12-byte integer vertex (`pos: [i16; 3]`, octahedral `i8x2` normal, `u8x2` UV, palette index, flags).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct PackedVertex12 {
    pub pos: [i16; 3],
    pub normal_oct: [i8; 2],
    pub uv: [u8; 2],
    pub palette_idx: u8,
    pub flags: u8,
}

/// Ultra-compact 8-byte integer vertex (`pos: [i16; 3]`, 4+4-bit octahedral normal, palette index).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct PackedVertex8 {
    pub pos: [i16; 3],
    pub normal_packed: u8,
    pub palette_idx: u8,
}

const _: () = {
    assert!(core::mem::size_of::<PackedVertex12>() == 12);
    assert!(core::mem::size_of::<PackedVertex8>() == 8);
};

/// `wgpu::VertexBufferLayout` for [`PackedVertex12`] (`3 x u32` packed integer fetch).
pub const VERTEX_12_ATTRS: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![0 => Uint32x3];

/// `wgpu::VertexBufferLayout` for [`PackedVertex8`] (`2 x u32` packed integer fetch).
pub const VERTEX_8_ATTRS: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![0 => Uint32x2];

impl PackedVertex12 {
    /// Vertex buffer layout descriptor for `wgpu` pipelines.
    pub const fn layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: 12,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &VERTEX_12_ATTRS,
        }
    }

    /// Pack a local-space position, unit normal, UV `[0, 1]`, palette index, and flags.
    pub fn pack(
        local_pos: [f32; 3],
        normal: [f32; 3],
        uv: [f32; 2],
        palette_idx: u8,
        flags: u8,
        quant_scale: f32,
    ) -> Self {
        Self {
            pos: quantize_pos_i16(local_pos, quant_scale),
            normal_oct: encode_octahedral_i8(normal),
            uv: [
                (uv[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (uv[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            ],
            palette_idx,
            flags,
        }
    }

    /// Pack an `.lpak` [`RenderVertex`] (`I16F16` pos, SNORM16 normal, UNORM16 UV) into 12 bytes.
    pub fn from_render_vertex(
        v: &RenderVertex,
        quant_scale: f32,
        palette_idx: u8,
        flags: u8,
    ) -> Self {
        let local_pos = [
            (v.pos[0] as f64 * FIXED_16_SCALE_F64) as f32,
            (v.pos[1] as f64 * FIXED_16_SCALE_F64) as f32,
            (v.pos[2] as f64 * FIXED_16_SCALE_F64) as f32,
        ];
        let normal = [
            v.normal[0] as f32 / 32_767.0,
            v.normal[1] as f32 / 32_767.0,
            v.normal[2] as f32 / 32_767.0,
        ];
        let uv = [v.uv[0] as f32 / 65_535.0, v.uv[1] as f32 / 65_535.0];
        Self::pack(local_pos, normal, uv, palette_idx, flags, quant_scale)
    }

    /// Unpack quantized local-space position back to meters.
    #[inline]
    pub fn unpack_pos(self, quant_scale: f32) -> [f32; 3] {
        dequantize_pos_i16(self.pos, quant_scale)
    }

    /// Unpack octahedral `i8x2` normal back to an approximate unit vector.
    #[inline]
    pub fn unpack_normal(self) -> [f32; 3] {
        decode_octahedral_i8(self.normal_oct)
    }
}

impl PackedVertex8 {
    /// Vertex buffer layout descriptor for `wgpu` pipelines.
    pub const fn layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: 8,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &VERTEX_8_ATTRS,
        }
    }

    /// Pack a local-space position, unit normal, and palette index into 8 bytes.
    pub fn pack(local_pos: [f32; 3], normal: [f32; 3], palette_idx: u8, quant_scale: f32) -> Self {
        Self {
            pos: quantize_pos_i16(local_pos, quant_scale),
            normal_packed: encode_octahedral_u8(normal),
            palette_idx,
        }
    }

    /// Pack an `.lpak` [`RenderVertex`] into 8 bytes.
    pub fn from_render_vertex(v: &RenderVertex, quant_scale: f32, palette_idx: u8) -> Self {
        let local_pos = [
            (v.pos[0] as f64 * FIXED_16_SCALE_F64) as f32,
            (v.pos[1] as f64 * FIXED_16_SCALE_F64) as f32,
            (v.pos[2] as f64 * FIXED_16_SCALE_F64) as f32,
        ];
        let normal = [
            v.normal[0] as f32 / 32_767.0,
            v.normal[1] as f32 / 32_767.0,
            v.normal[2] as f32 / 32_767.0,
        ];
        Self::pack(local_pos, normal, palette_idx, quant_scale)
    }

    /// Unpack quantized local-space position back to meters.
    #[inline]
    pub fn unpack_pos(self, quant_scale: f32) -> [f32; 3] {
        dequantize_pos_i16(self.pos, quant_scale)
    }

    /// Unpack 4+4-bit octahedral normal back to an approximate unit vector.
    #[inline]
    pub fn unpack_normal(self) -> [f32; 3] {
        decode_octahedral_u8(self.normal_packed)
    }
}

/// Quantize a local-space position into `[i16; 3]` saturating cleanly to `[i16::MIN, i16::MAX]`.
#[inline]
pub fn quantize_pos_i16(local_pos: [f32; 3], quant_scale: f32) -> [i16; 3] {
    let inv = if quant_scale.is_finite() && quant_scale > 0.0 {
        1.0 / quant_scale
    } else {
        1.0 / DEFAULT_QUANT_SCALE
    };
    let q = |v: f32| -> i16 {
        if !v.is_finite() {
            return 0;
        }
        (v * inv).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16
    };
    [q(local_pos[0]), q(local_pos[1]), q(local_pos[2])]
}

/// Dequantize `[i16; 3]` local-space position using `quant_scale`.
#[inline]
pub fn dequantize_pos_i16(pos: [i16; 3], quant_scale: f32) -> [f32; 3] {
    [
        pos[0] as f32 * quant_scale,
        pos[1] as f32 * quant_scale,
        pos[2] as f32 * quant_scale,
    ]
}

#[inline]
fn normalize_or_up(n: [f32; 3]) -> [f32; 3] {
    let len_sq = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
    if len_sq > 1e-12 && len_sq.is_finite() {
        let inv = len_sq.sqrt().recip();
        [n[0] * inv, n[1] * inv, n[2] * inv]
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Project a unit vector onto the `[-1, 1]^2` octahedral plane.
fn oct_encode_f32(n: [f32; 3]) -> [f32; 2] {
    let n = normalize_or_up(n);
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    let mut ox = n[0] / l1;
    let mut oy = n[1] / l1;
    if n[2] < 0.0 {
        let sx = if ox >= 0.0 { 1.0 } else { -1.0 };
        let sy = if oy >= 0.0 { 1.0 } else { -1.0 };
        let new_x = (1.0 - oy.abs()) * sx;
        let new_y = (1.0 - ox.abs()) * sy;
        ox = new_x;
        oy = new_y;
    }
    [ox.clamp(-1.0, 1.0), oy.clamp(-1.0, 1.0)]
}

/// Reconstruct a unit vector from `[-1, 1]^2` octahedral coordinates.
fn oct_decode_f32(oct: [f32; 2]) -> [f32; 3] {
    let mut x = oct[0];
    let mut y = oct[1];
    let z = 1.0 - x.abs() - y.abs();
    if z < 0.0 {
        let sx = if x >= 0.0 { 1.0 } else { -1.0 };
        let sy = if y >= 0.0 { 1.0 } else { -1.0 };
        let old_x = x;
        x = (1.0 - y.abs()) * sx;
        y = (1.0 - old_x.abs()) * sy;
    }
    normalize_or_up([x, y, z])
}

/// Encode a unit normal into signed `i8x2` (`[-127, 127]`).
#[inline]
pub fn encode_octahedral_i8(normal: [f32; 3]) -> [i8; 2] {
    let [ox, oy] = oct_encode_f32(normal);
    [
        (ox * 127.0).round().clamp(-127.0, 127.0) as i8,
        (oy * 127.0).round().clamp(-127.0, 127.0) as i8,
    ]
}

/// Decode signed `i8x2` octahedral normal into a unit vector.
#[inline]
pub fn decode_octahedral_i8(oct: [i8; 2]) -> [f32; 3] {
    oct_decode_f32([
        (oct[0] as f32 / 127.0).clamp(-1.0, 1.0),
        (oct[1] as f32 / 127.0).clamp(-1.0, 1.0),
    ])
}

/// Encode a unit normal into a single `u8` (low 4 bits = `x` in `0..=15`, high 4 bits = `y` in `0..=15`).
#[inline]
pub fn encode_octahedral_u8(normal: [f32; 3]) -> u8 {
    let [ox, oy] = oct_encode_f32(normal);
    let qx = ((ox * 0.5 + 0.5) * 15.0).round().clamp(0.0, 15.0) as u8;
    let qy = ((oy * 0.5 + 0.5) * 15.0).round().clamp(0.0, 15.0) as u8;
    (qx & 0x0F) | ((qy & 0x0F) << 4)
}

/// Decode a single-byte 4+4-bit octahedral normal into a unit vector.
#[inline]
pub fn decode_octahedral_u8(packed: u8) -> [f32; 3] {
    let qx = (packed & 0x0F) as f32 / 15.0;
    let qy = ((packed >> 4) & 0x0F) as f32 / 15.0;
    oct_decode_f32([qx * 2.0 - 1.0, qy * 2.0 - 1.0])
}
