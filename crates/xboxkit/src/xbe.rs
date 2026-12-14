//! XBE header / certificate parsing and the attach (`default.xbe`) patching helpers.

use image::imageops::{self, FilterType};
use image::{Rgb, RgbImage};

use crate::{Result, format_err, le_u32, utf8_z};

pub const HEADER_SIZE: usize = 0x178;
pub const CERTIFICATE_SIZE: usize = 464;
const SECTION_HEADER_SIZE: usize = 56;
const TITLE_IMAGE_SECTION_SIZE: u32 = 49206;
const TITLE_IMAGE_PIXELS: usize = 128 * 128 * 3;

/// The fields of the XBE image header that the tools need.
#[derive(Debug, Clone, Copy)]
pub struct XbeHeader {
    pub base: u32,
    pub certificate_addr: u32,
    pub sections: u32,
    pub section_headers_addr: u32,
    pub logo_bitmap_addr: u32,
    pub logo_bitmap_size: u32,
}

impl XbeHeader {
    pub fn parse(xbe: &[u8]) -> Result<Self> {
        if xbe.len() < HEADER_SIZE {
            return format_err("XBE is too small.");
        }
        Ok(Self {
            base: le_u32(xbe, 0x104),
            certificate_addr: le_u32(xbe, 0x118),
            sections: le_u32(xbe, 0x11C),
            section_headers_addr: le_u32(xbe, 0x120),
            logo_bitmap_addr: le_u32(xbe, 0x170),
            logo_bitmap_size: le_u32(xbe, 0x174),
        })
    }

    /// File offset of a virtual address within the headers.
    fn offset(&self, address: u32) -> Option<usize> {
        address.checked_sub(self.base).map(|o| o as usize)
    }

    fn certificate_offset(&self, len: usize) -> Result<usize> {
        match self.offset(self.certificate_addr) {
            Some(o) if o + CERTIFICATE_SIZE <= len => Ok(o),
            _ => format_err("XBE certificate is out of range."),
        }
    }
}

#[derive(Debug, Clone)]
pub struct XbeCertificate {
    pub size: u32,
    pub time_date: u32,
    pub title_id: u32,
    /// UTF-16LE, NUL padded.
    pub title_name: [u8; 80],
    pub alt_title_ids: [u32; 16],
    pub allowed_media: u32,
    pub game_region: u32,
    pub game_ratings: u32,
    pub disk_number: u32,
    /// Version with the top (attach "force update") bit cleared.
    pub version: u32,
}

impl XbeCertificate {
    pub fn title(&self) -> String {
        crate::utf16_z(&self.title_name)
    }

    pub fn region_string(&self) -> String {
        game_region_to_string(self.game_region)
    }
}

/// Reads the certificate of an XBE.
pub fn read_certificate(xbe: &[u8]) -> Result<XbeCertificate> {
    let header = XbeHeader::parse(xbe)?;
    let o = header.certificate_offset(xbe.len())?;
    let c = &xbe[o..o + CERTIFICATE_SIZE];
    let mut alt_title_ids = [0u32; 16];
    for (i, id) in alt_title_ids.iter_mut().enumerate() {
        *id = le_u32(c, 92 + i * 4);
    }
    Ok(XbeCertificate {
        size: le_u32(c, 0),
        time_date: le_u32(c, 4),
        title_id: le_u32(c, 8),
        title_name: c[12..92].try_into().unwrap(),
        alt_title_ids,
        allowed_media: le_u32(c, 156),
        game_region: le_u32(c, 160),
        game_ratings: le_u32(c, 164),
        disk_number: le_u32(c, 168),
        version: le_u32(c, 172) & 0x7FFF_FFFF,
    })
}

/// Region code as used by the RepackList database: `USA`, `PAL`, `JPN`, `GLO`, `USA-PAL`...
pub fn game_region_to_string(region: u32) -> String {
    let mut result = String::new();
    let mut prepend = |s: &str| {
        result = if result.is_empty() { s.to_string() } else { format!("{s}-{result}") };
    };
    if region & 0x8000_0000 != 0 {
        prepend("DBG");
    }
    if region & 7 == 7 {
        prepend("GLO");
    } else {
        if region & 4 != 0 {
            prepend("PAL");
        }
        if region & 2 != 0 {
            prepend("JPN");
        }
        if region & 1 != 0 {
            prepend("USA");
        }
    }
    result
}

pub fn allowed_media_to_string(media: u32) -> String {
    const FLAGS: [(u32, &str); 12] = [
        (0x1, "HARD_DISK"),
        (0x2, "DVD_X2"),
        (0x4, "DVD_CD"),
        (0x8, "CD"),
        (0x10, "DVD_5_RO"),
        (0x20, "DVD_9_RO"),
        (0x40, "DVD_5_RW"),
        (0x80, "DVD_9_RW"),
        (0x100, "DONGLE"),
        (0x200, "MEDIA_BOARD"),
        (0x4000_0000, "NONSECURE_HARD_DISK"),
        (0x8000_0000, "NONSECURE_MODE"),
    ];
    let mut result = String::new();
    for (flag, name) in FLAGS {
        if media & flag != 0 {
            result = if result.is_empty() { name.to_string() } else { format!("{name}, {result}") };
        }
    }
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageType {
    Logo,
    Title,
    Save,
}

struct Section {
    name: String,
    raw_addr: u32,
    raw_size: u32,
}

fn sections(xbe: &[u8], header: &XbeHeader) -> Vec<Section> {
    let mut result = Vec::new();
    let Some(table) = header.offset(header.section_headers_addr) else { return result };
    for i in 0..header.sections as usize {
        let o = table + i * SECTION_HEADER_SIZE;
        if o + SECTION_HEADER_SIZE > xbe.len() {
            break;
        }
        let name_addr = le_u32(xbe, o + 20);
        let name = match header.offset(name_addr).filter(|_| name_addr != 0) {
            Some(n) if n < xbe.len() => utf8_z(&xbe[n..(n + 20).min(xbe.len())]),
            _ => String::new(),
        };
        result.push(Section { name, raw_addr: le_u32(xbe, o + 12), raw_size: le_u32(xbe, o + 16) });
    }
    result
}

/// Extracts the logo bitmap or the `$$XTIMAGE` / `$$XSIMAGE` section.
pub fn read_image(xbe: &[u8], kind: ImageType) -> Option<Vec<u8>> {
    let header = XbeHeader::parse(xbe).ok()?;
    header.certificate_offset(xbe.len()).ok()?;
    let slice = |start: usize, len: usize| xbe.get(start..(start + len).min(xbe.len())).map(<[u8]>::to_vec);
    if kind == ImageType::Logo {
        return slice(header.offset(header.logo_bitmap_addr)?, header.logo_bitmap_size as usize);
    }
    let wanted = if kind == ImageType::Title { "$$XTIMAGE" } else { "$$XSIMAGE" };
    let section = sections(xbe, &header).into_iter().find(|s| s.name == wanted)?;
    slice(section.raw_addr as usize, section.raw_size as usize)
}

/// Replaces the attach XBE's 128x128 title image with `image` (JPEG/PNG bytes).
pub fn replace_title_image(xbe: &mut [u8], image: &[u8]) -> Result<()> {
    let decoded =
        image::load_from_memory(image).map_err(|e| crate::Error::Format(format!("Unable to load image: {e}")))?;
    let resized = imageops::resize(&decoded.to_rgba8(), 128, 128, FilterType::CatmullRom);
    // Flip vertically (BMP rows are bottom-up), composite over black, store as BGR.
    let mut bgr = Vec::with_capacity(TITLE_IMAGE_PIXELS);
    for y in (0..128).rev() {
        for x in 0..128 {
            let [r, g, b, a] = resized.get_pixel(x, y).0;
            let blend = |c: u8| ((c as u32 * a as u32 + 127) / 255) as u8;
            bgr.extend_from_slice(&[blend(b), blend(g), blend(r)]);
        }
    }

    let header = XbeHeader::parse(xbe)?;
    header.certificate_offset(xbe.len())?;
    let section =
        sections(xbe, &header).into_iter().find(|s| s.name == "$$XTIMAGE" && s.raw_size == TITLE_IMAGE_SECTION_SIZE);
    let Some(section) = section else {
        return format_err("Attach XBE has no title image section.");
    };
    let start = section.raw_addr as usize + (TITLE_IMAGE_SECTION_SIZE as usize - TITLE_IMAGE_PIXELS);
    match xbe.get_mut(start..start + TITLE_IMAGE_PIXELS) {
        Some(dest) => {
            dest.copy_from_slice(&bgr);
            Ok(())
        }
        None => format_err("Attach XBE title image is out of range."),
    }
}

/// Copies a game's raw XPR title image into an attach whose `$$XTIMAGE` section is itself an XPR texture
/// (the trainer-menu attach), zero-filling the rest of the section. Fails if either is not XPR or it does not fit.
pub fn copy_xpr_title_image(xbe: &mut [u8], xpr: &[u8]) -> Result<()> {
    const XPR_MAGIC: &[u8; 4] = b"XPR0";
    if !xpr.starts_with(XPR_MAGIC) {
        return format_err("Game title image is not an XPR texture.");
    }
    let header = XbeHeader::parse(xbe)?;
    let Some(section) = sections(xbe, &header).into_iter().find(|s| s.name == "$$XTIMAGE") else {
        return format_err("Attach XBE has no title image section.");
    };
    let start = section.raw_addr as usize;
    let size = section.raw_size as usize;
    match xbe.get_mut(start..start + size) {
        Some(slot) if slot.starts_with(XPR_MAGIC) && xpr.len() <= size => {
            slot[..xpr.len()].copy_from_slice(xpr);
            slot[xpr.len()..].fill(0);
            Ok(())
        }
        _ => format_err("Attach title image slot does not fit the game's XPR."),
    }
}

/// Puts a game's title image into an attach: the 128x128 BMP slot gets the converted `image`, an XPR slot
/// gets the game's raw `xpr`.
pub fn replace_attach_title_image(xbe: &mut [u8], xpr: &[u8], image: &[u8]) -> Result<()> {
    replace_title_image(xbe, image).or_else(|_| copy_xpr_title_image(xbe, xpr))
}

/// Builds the attach `default.xbe`: copies the game's certificate into the attach XBE,
/// with the title name replaced and the version's top bit set so title updates still apply.
pub fn replace_cert_info(attach: &[u8], donor: &[u8], title: &str) -> Result<Vec<u8>> {
    let attach_header = XbeHeader::parse(attach)?;
    let attach_cert = attach_header.certificate_offset(attach.len())?;
    let donor_header = XbeHeader::parse(donor)?;
    let donor_cert = donor_header.certificate_offset(donor.len())?;

    let mut cert = donor[donor_cert..donor_cert + CERTIFICATE_SIZE].to_vec();
    cert[12..92].fill(0);
    let name: Vec<u8> = title.encode_utf16().flat_map(u16::to_le_bytes).take(80).collect();
    cert[12..12 + name.len()].copy_from_slice(&name);

    let mut output = attach.to_vec();
    output[attach_cert..attach_cert + CERTIFICATE_SIZE].copy_from_slice(&cert);
    output[attach_cert + 175] |= 0x80;
    Ok(output)
}

/// Pixel helper kept for callers that want an RGB thumbnail.
pub fn to_rgb(image: &image::DynamicImage) -> RgbImage {
    let rgba = image.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, _] = rgba.get_pixel(x, y).0;
        Rgb([r, g, b])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions() {
        assert_eq!(game_region_to_string(1), "USA");
        assert_eq!(game_region_to_string(5), "USA-PAL");
        assert_eq!(game_region_to_string(3), "USA-JPN");
        assert_eq!(game_region_to_string(7), "GLO");
        assert_eq!(game_region_to_string(0x8000_0001), "USA-DBG");
        assert_eq!(allowed_media_to_string(3), "DVD_X2, HARD_DISK");
    }
}
