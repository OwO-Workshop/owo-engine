//! Minimal pure-Rust RGBA8 PNG encoder and decoder (stored DEFLATE + IEEE CRC32 + Adler-32).
//!
//! Zero external dependencies so `Cargo.lock` stays untouched across parallel worktrees.
// shortcut: supports stored-DEFLATE filter-0 8-bit RGBA PNGs only; switch to `png` crate if compressed external baselines are needed.

use crate::capture::{MAX_PNG_DIM, RgbaImage};
use crate::error::RenderError;

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const MAX_STORED_BLOCK: usize = 65_535;
const ADLER_MOD: u32 = 65_521;

/// Encode tightly-packed RGBA8 pixels into a valid uncompressed (stored-DEFLATE) PNG byte stream.
pub fn encode_rgba8_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, RenderError> {
    if width == 0 || height == 0 || width > MAX_PNG_DIM || height > MAX_PNG_DIM {
        return Err(RenderError::InvalidCaptureDimensions {
            width,
            height,
            max_dim: MAX_PNG_DIM,
        });
    }
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| RenderError::PngCodec("row byte length overflow".into()))?;
    let expected_len = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| RenderError::PngCodec("image byte length overflow".into()))?;
    if rgba.len() != expected_len {
        return Err(RenderError::ImageBufferLengthMismatch {
            expected: expected_len,
            actual: rgba.len(),
        });
    }

    // Build filtered scanlines (filter type 0 = None per row).
    let raw_len = (row_bytes + 1) * (height as usize);
    let mut raw = Vec::with_capacity(raw_len);
    for row in rgba.chunks_exact(row_bytes) {
        raw.push(0u8);
        raw.extend_from_slice(row);
    }

    // Wrap raw scanlines in a zlib stream of stored DEFLATE blocks.
    let block_count = raw.len().div_ceil(MAX_STORED_BLOCK).max(1);
    let mut zlib = Vec::with_capacity(2 + raw.len() + block_count * 5 + 4);
    zlib.extend_from_slice(&[0x78, 0x01]); // CMF=8 (deflate, 32K), FLG=0x01 (no dict, FCHECK valid)
    let mut offset = 0usize;
    while offset < raw.len() {
        let end = (offset + MAX_STORED_BLOCK).min(raw.len());
        let is_final = end == raw.len();
        let len = (end - offset) as u16;
        let nlen = !len;
        zlib.push(u8::from(is_final)); // BFINAL | BTYPE=00 (stored)
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&nlen.to_le_bytes());
        zlib.extend_from_slice(&raw[offset..end]);
        offset = end;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = Vec::with_capacity(PNG_SIGNATURE.len() + 25 + 12 + zlib.len() + 12);
    out.extend_from_slice(&PNG_SIGNATURE);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type RGBA
    ihdr[10] = 0; // deflate compression
    ihdr[11] = 0; // adaptive filter method
    ihdr[12] = 0; // non-interlaced
    write_chunk(&mut out, *b"IHDR", &ihdr)?;
    write_chunk(&mut out, *b"IDAT", &zlib)?;
    write_chunk(&mut out, *b"IEND", &[])?;
    Ok(out)
}

/// Decode an 8-bit non-interlaced filter-0 RGBA PNG stored with uncompressed DEFLATE blocks.
pub fn decode_rgba8_png(bytes: &[u8]) -> Result<RgbaImage, RenderError> {
    if bytes.len() < PNG_SIGNATURE.len() || bytes[..8] != PNG_SIGNATURE {
        return Err(RenderError::PngCodec("invalid PNG signature".into()));
    }
    let mut cursor = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut expected_raw = 0usize;
    let mut max_idat = 0usize;
    let mut saw_ihdr = false;
    let mut saw_idat = false;
    let mut idat_closed = false;
    let mut saw_iend = false;
    let mut idat = Vec::new();

    while cursor < bytes.len() {
        if cursor + 12 > bytes.len() {
            return Err(RenderError::PngCodec("truncated PNG chunk header".into()));
        }
        let len = u32::from_be_bytes([
            bytes[cursor],
            bytes[cursor + 1],
            bytes[cursor + 2],
            bytes[cursor + 3],
        ]) as usize;
        let chunk_type = &bytes[cursor + 4..cursor + 8];
        let data_start = cursor + 8;
        let data_end = data_start
            .checked_add(len)
            .ok_or_else(|| RenderError::PngCodec("chunk length overflow".into()))?;
        let crc_end = data_end
            .checked_add(4)
            .ok_or_else(|| RenderError::PngCodec("chunk CRC overflow".into()))?;
        if crc_end > bytes.len() {
            return Err(RenderError::PngCodec("truncated PNG chunk body".into()));
        }
        let expected_crc = u32::from_be_bytes([
            bytes[data_end],
            bytes[data_end + 1],
            bytes[data_end + 2],
            bytes[data_end + 3],
        ]);
        if expected_crc != crc32(&bytes[cursor + 4..data_end]) {
            return Err(RenderError::PngCodec("PNG chunk CRC mismatch".into()));
        }
        let data = &bytes[data_start..data_end];
        cursor = crc_end;

        match chunk_type {
            b"IHDR" => {
                if saw_ihdr || data.len() != 13 {
                    return Err(RenderError::PngCodec("invalid IHDR chunk".into()));
                }
                width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                if width == 0 || height == 0 || width > MAX_PNG_DIM || height > MAX_PNG_DIM {
                    return Err(RenderError::PngCodec(format!(
                        "unsupported PNG dimensions {width}x{height}"
                    )));
                }
                if data[8] != 8 || data[9] != 6 || data[10] != 0 || data[11] != 0 || data[12] != 0 {
                    return Err(RenderError::PngCodec(
                        "only 8-bit non-interlaced RGBA PNGs are supported".into(),
                    ));
                }
                let row_bytes = (width as usize) * 4;
                expected_raw = (row_bytes + 1) * (height as usize);
                // Bound total IDAT bytes before allocating: stored DEFLATE overhead is <= 5 bytes/block + 6 bytes zlib.
                max_idat = expected_raw + expected_raw.div_ceil(MAX_STORED_BLOCK) * 5 + 64;
                saw_ihdr = true;
            }
            b"IDAT" => {
                if !saw_ihdr {
                    return Err(RenderError::PngCodec("IDAT appeared before IHDR".into()));
                }
                if idat_closed {
                    return Err(RenderError::PngCodec(
                        "non-consecutive IDAT chunks are invalid".into(),
                    ));
                }
                if idat.len().saturating_add(data.len()) > max_idat {
                    return Err(RenderError::PngCodec(
                        "IDAT payload exceeds expected stored image size".into(),
                    ));
                }
                saw_idat = true;
                idat.extend_from_slice(data);
            }
            b"IEND" => {
                if !data.is_empty() {
                    return Err(RenderError::PngCodec("IEND chunk must be empty".into()));
                }
                if cursor != bytes.len() {
                    return Err(RenderError::PngCodec("trailing bytes after IEND".into()));
                }
                saw_iend = true;
                break;
            }
            _ => {
                if saw_idat {
                    idat_closed = true;
                }
            }
        }
    }

    if !saw_ihdr || !saw_idat || !saw_iend {
        return Err(RenderError::PngCodec(
            "missing required IHDR, IDAT, or IEND chunk".into(),
        ));
    }

    let raw = decode_zlib_stored(&idat, expected_raw)?;
    if raw.len() != expected_raw {
        return Err(RenderError::PngCodec(format!(
            "scanline length mismatch: expected {expected_raw}, got {}",
            raw.len()
        )));
    }

    let row_bytes = (width as usize) * 4;
    let stride = row_bytes + 1;
    let mut pixels = Vec::with_capacity(row_bytes * (height as usize));
    for y in 0..height as usize {
        let filter = raw[y * stride];
        if filter != 0 {
            return Err(RenderError::PngCodec(format!(
                "unsupported PNG filter type {filter} (expected 0)"
            )));
        }
        pixels.extend_from_slice(&raw[y * stride + 1..(y + 1) * stride]);
    }

    RgbaImage::new(width, height, pixels)
}

fn decode_zlib_stored(zlib: &[u8], max_out: usize) -> Result<Vec<u8>, RenderError> {
    if zlib.len() < 6 {
        return Err(RenderError::PngCodec("zlib stream too short".into()));
    }
    let cmf = zlib[0];
    let flg = zlib[1];
    if (cmf & 0x0f) != 8 || (cmf >> 4) > 7 || ((u16::from(cmf) << 8) | u16::from(flg)) % 31 != 0 {
        return Err(RenderError::PngCodec("invalid zlib header".into()));
    }
    if (flg & 0x20) != 0 {
        return Err(RenderError::PngCodec(
            "preset zlib dictionary not supported".into(),
        ));
    }

    let payload_end = zlib.len() - 4;
    let mut pos = 2usize;
    let mut out = Vec::with_capacity(max_out.min(payload_end));
    let mut saw_final = false;

    while pos < payload_end {
        let header = zlib[pos];
        pos += 1;
        let is_final = (header & 0x01) != 0;
        let btype = (header >> 1) & 0x03;
        if btype != 0 {
            return Err(RenderError::PngCodec(
                "only stored (uncompressed) DEFLATE blocks are supported".into(),
            ));
        }
        if pos + 4 > payload_end {
            return Err(RenderError::PngCodec(
                "truncated DEFLATE stored block".into(),
            ));
        }
        let len = u16::from_le_bytes([zlib[pos], zlib[pos + 1]]);
        let nlen = u16::from_le_bytes([zlib[pos + 2], zlib[pos + 3]]);
        pos += 4;
        if len != !nlen {
            return Err(RenderError::PngCodec(
                "DEFLATE stored block LEN/NLEN mismatch".into(),
            ));
        }
        let end = pos + usize::from(len);
        if end > payload_end {
            return Err(RenderError::PngCodec(
                "DEFLATE stored block exceeds IDAT payload".into(),
            ));
        }
        if out.len().saturating_add(usize::from(len)) > max_out {
            return Err(RenderError::PngCodec(
                "decoded PNG scanlines exceed IHDR dimensions".into(),
            ));
        }
        out.extend_from_slice(&zlib[pos..end]);
        pos = end;
        if is_final {
            saw_final = true;
            break;
        }
    }

    if !saw_final || pos != payload_end {
        return Err(RenderError::PngCodec(
            "missing final DEFLATE block or trailing bytes before Adler-32".into(),
        ));
    }
    let expected_adler = u32::from_be_bytes([
        zlib[payload_end],
        zlib[payload_end + 1],
        zlib[payload_end + 2],
        zlib[payload_end + 3],
    ]);
    if adler32(&out) != expected_adler {
        return Err(RenderError::PngCodec(
            "zlib Adler-32 checksum mismatch".into(),
        ));
    }
    Ok(out)
}

fn write_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) -> Result<(), RenderError> {
    let len = u32::try_from(data.len())
        .map_err(|_| RenderError::PngCodec("PNG chunk exceeds u32 length".into()))?;
    out.extend_from_slice(&len.to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let crc = crc32(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
    Ok(())
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in bytes {
        s1 = (s1 + u32::from(b)) % ADLER_MOD;
        s2 = (s2 + s1) % ADLER_MOD;
    }
    (s2 << 16) | s1
}
