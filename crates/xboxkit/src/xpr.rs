//! XPR0 / DDS texture decoding (DXT1, DXT3 and swizzled linear formats).

use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat, RgbaImage};

use crate::{le_u16, le_u32};

const XPR_MAGIC: u32 = 0x3052_5058; // "XPR0"
const DDS_MAGIC: u32 = 0x2053_4444; // "DDS "
const JPEG_QUALITY: u8 = 75;

fn rgb565(c: u16) -> [u8; 3] {
    let r = ((c & 0xF800) >> 11) as u8;
    let g = ((c & 0x07E0) >> 5) as u8;
    let b = (c & 0x1F) as u8;
    [r << 3 | r >> 2, g << 2 | g >> 3, b << 3 | b >> 2]
}

fn dxt_palette(block: &[u8], dxt1: bool) -> [[u8; 4]; 4] {
    let c0 = le_u16(block, 0);
    let c1 = le_u16(block, 2);
    let (a, b) = (rgb565(c0), rgb565(c1));
    let mix = |w0: u32, w1: u32, d: u32| -> [u8; 4] {
        [
            ((w0 * a[0] as u32 + w1 * b[0] as u32) / d) as u8,
            ((w0 * a[1] as u32 + w1 * b[1] as u32) / d) as u8,
            ((w0 * a[2] as u32 + w1 * b[2] as u32) / d) as u8,
            255,
        ]
    };
    let first = [a[0], a[1], a[2], 255];
    let second = [b[0], b[1], b[2], 255];
    if !dxt1 || c0 > c1 {
        [first, second, mix(2, 1, 3), mix(1, 2, 3)]
    } else {
        [first, second, mix(1, 1, 2), [0, 0, 0, 0]]
    }
}

fn decode_dxt(src: &[u8], image: &mut RgbaImage, dxt3: bool) -> Option<()> {
    let block_size = if dxt3 { 16 } else { 8 };
    let (width, height) = image.dimensions();
    let mut offset = 0;
    for y in (0..height).step_by(4) {
        for x in (0..width).step_by(4) {
            let block = src.get(offset..offset + block_size)?;
            offset += block_size;
            let (alpha, colour) = if dxt3 { (Some(&block[0..8]), &block[8..16]) } else { (None, block) };
            let palette = dxt_palette(colour, !dxt3);
            for dy in 0..4 {
                let row = colour[4 + dy as usize];
                let row_alpha = alpha.map(|a| le_u16(a, dy as usize * 2));
                for dx in 0..4 {
                    let mut pixel = palette[((row >> (dx * 2)) & 3) as usize];
                    if let Some(ra) = row_alpha {
                        let a = ((ra >> (dx * 4)) & 0xF) as u8;
                        pixel[3] = a | a << 4;
                    }
                    if x + dx < width && y + dy < height {
                        image.put_pixel(x + dx, y + dy, image::Rgba(pixel));
                    }
                }
            }
        }
    }
    Some(())
}

/// Morton-order unswizzle of an Xbox texture.
fn unswizzle(src: &[u8], depth: u32, width: u32, height: u32) -> Option<Vec<u8>> {
    let spread = |v: u32| (0..16).fold(0u32, |acc, bit| acc | ((v >> bit) & 1) << (2 * bit));
    let mut dest = vec![0u8; (width * height * depth) as usize];
    let mut d = 0usize;
    for y in 0..height {
        let sy = if y < width { spread(y) << 1 } else { (spread(y % width) << 1) + y / width * width * width };
        for x in 0..width {
            let sx = if x < height * 2 {
                spread(x)
            } else {
                spread(x % (2 * height)) + x / (2 * height) * 2 * height * height
            };
            let s = ((sx + sy) * depth) as usize;
            dest[d..d + depth as usize].copy_from_slice(src.get(s..s + depth as usize)?);
            d += depth as usize;
        }
    }
    Some(dest)
}

fn decode_linear(src: &[u8], image: &mut RgbaImage, format: u32) -> Option<()> {
    let (width, height) = image.dimensions();
    let depth = if matches!(format, 0x04 | 0x05) { 2 } else { 4 };
    let buffer = unswizzle(src, depth, width, height)?;
    for (i, px) in buffer.chunks_exact(depth as usize).enumerate() {
        let (x, y) = (i as u32 % width, i as u32 / width);
        let rgba = match format {
            0x04 => [(px[1] & 0x0F) << 4, px[0] & 0xF0, (px[0] & 0x0F) << 4, px[1] & 0xF0], // A4R4G4B4
            0x05 => [px[1] & 0xF8, (px[0] & 0xE0) >> 3 | (px[1] & 0x07) << 5, (px[0] & 0x1F) << 3, 255], // R5G6B5
            0x06 => [px[2], px[1], px[0], px[3]],                                           // A8R8G8B8
            0x07 => [px[2], px[1], px[0], 255],                                             // X8R8G8B8
            0x3C => [px[3], px[2], px[1], px[0]],                                           // R8G8B8A8
            _ => return None,
        };
        image.put_pixel(x, y, image::Rgba(rgba));
    }
    Some(())
}

fn encode(image: &DynamicImage, format: ImageFormat) -> Option<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    match format {
        ImageFormat::Jpeg => {
            let rgb = image.to_rgb8();
            JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY).encode_image(&rgb).ok()?;
        }
        _ => image.write_to(&mut out, format).ok()?,
    }
    Some(out.into_inner())
}

fn dds_to_png(input: &[u8]) -> Option<Vec<u8>> {
    // DDS: magic, then a 124 byte header; height @+12, width @+16, FourCC @+84.
    if input.len() < 128 {
        return None;
    }
    let height = le_u32(input, 12);
    let width = le_u32(input, 16);
    let four_cc = le_u32(input, 84);
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return None;
    }
    let mut image = RgbaImage::new(width, height);
    let data = &input[128..];
    match four_cc {
        0x3154_5844 => decode_dxt(data, &mut image, false)?, // DXT1
        0x3354_5844 => decode_dxt(data, &mut image, true)?,  // DXT3
        _ => return None,
    }
    encode(&DynamicImage::ImageRgba8(image), ImageFormat::Png)
}

/// Converts an XBE title image (XPR0 texture, DDS or a plain image) to JPEG or PNG bytes,
/// suitable for a `default.tbn`.
pub fn convert_to_image(input: &[u8]) -> Option<Vec<u8>> {
    if input.len() < 4 {
        return None;
    }
    let magic = le_u32(input, 0);
    if magic == DDS_MAGIC {
        return dds_to_png(input);
    }
    if magic != XPR_MAGIC {
        let image = image::load_from_memory(input).ok()?;
        return encode(&image, ImageFormat::Png);
    }
    encode(&DynamicImage::ImageRgba8(decode_xpr(input)?), ImageFormat::Jpeg)
}

/// Decodes a single-texture XPR0 resource.
pub fn decode_xpr(input: &[u8]) -> Option<RgbaImage> {
    if input.len() < 28 || le_u32(input, 0) != XPR_MAGIC {
        return None;
    }
    let total_size = le_u32(input, 4) as usize;
    let header_size = le_u32(input, 8) as usize;
    let flags = le_u32(input, 12);
    if total_size > input.len() || flags & 0xFFFF != 1 || (flags >> 16) & 7 != 4 {
        return None;
    }
    if le_u32(input, 16) != 0 || le_u32(input, 20) != 0 {
        return None;
    }
    let format = le_u32(input, 24);
    let log2 = (format >> 24) & 0xFF;
    if !(2..=12).contains(&log2) {
        return None;
    }
    let dimension = 1u32 << log2;
    if input.len() < 32 || le_u32(input, 28) != 0 {
        return None;
    }
    if header_size != 32 && (input.len() < 36 || le_u32(input, 32) != 0xFFFF_FFFF) {
        return None;
    }
    let data = input.get(header_size..total_size)?;
    let mut image = RgbaImage::new(dimension, dimension);
    match (format >> 8) & 0xFF {
        0x0C => decode_dxt(data, &mut image, false)?,
        0x0E => decode_dxt(data, &mut image, true)?,
        f @ (0x04 | 0x05 | 0x06 | 0x07 | 0x3C) => decode_linear(data, &mut image, f)?,
        _ => return None,
    }
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unswizzle_identity_for_small() {
        // A 2x2 texture: Morton order (0,0),(1,0),(0,1),(1,1) equals row-major.
        let src = [0u8, 1, 2, 3];
        assert_eq!(unswizzle(&src, 1, 2, 2).unwrap(), vec![0, 1, 2, 3]);
    }
}
