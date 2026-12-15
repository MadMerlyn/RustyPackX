//! Looking inside an image: its parts, XBE and files; reading every sector to verify it; CRCs.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use xboxkit::xdvdfs::{self, Walk};
use xboxkit::{Container, ContainerKind, SECTOR_SIZE, Sector, slices_from_file, xbe};

use crate::archive;
use crate::preflight::XbeIdentity;
use crate::utility::extension_lower;

/// Stop listing unreadable sectors after this many (the count keeps going).
const MAX_LISTED_BAD: usize = 100;

#[derive(Debug, Clone)]
pub struct ImageInfo {
    pub path: PathBuf,
    /// "ISO" or "CCI".
    pub kind: &'static str,
    /// Every part of a split image, with its size on disk.
    pub slices: Vec<(PathBuf, u64)>,
    pub total_sectors: u32,
    /// First sector of the game partition; non-zero when a video partition is present.
    pub base_sector: u32,
    pub xbe: Option<XbeIdentity>,
    /// The XBE's title image as PNG or JPEG bytes.
    pub title_image: Option<Vec<u8>>,
    /// Files in the image: path and size.
    pub files: Vec<(String, u64)>,
    /// Problems found without reading every sector (missing parts...).
    pub problems: Vec<String>,
}

impl ImageInfo {
    /// Size of the image's sectors (what an uncompressed ISO of it takes).
    pub fn image_bytes(&self) -> u64 {
        self.total_sectors as u64 * SECTOR_SIZE as u64
    }

    /// Size of the parts on disk.
    pub fn file_bytes(&self) -> u64 {
        self.slices.iter().map(|(_, s)| s).sum()
    }

    /// Total size of the files inside.
    pub fn content_bytes(&self) -> u64 {
        self.files.iter().map(|(_, s)| s).sum()
    }
}

fn open(path: &Path) -> Result<Container, String> {
    let kind = ContainerKind::detect(path).ok_or("Not an .iso or .cci image.")?;
    Container::open_as(path, kind).map_err(|e| format!("Unable to open the image ({e})."))
}

/// Reads an image's layout, XBE and file list (quick: does not read the whole image).
pub fn inspect(path: &Path) -> Result<ImageInfo, String> {
    let mut container = open(path)?;
    let kind = match container.kind() {
        ContainerKind::Iso => "ISO",
        ContainerKind::Cci => "CCI",
    };
    let slices: Vec<(PathBuf, u64)> = slices_from_file(path)
        .into_iter()
        .map(|p| {
            let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            (p, size)
        })
        .collect();
    let mut problems = Vec::new();
    problems.extend(slice_gaps(&slices));

    let (mut identity, mut title_image) = (None, None);
    match xdvdfs::read_default(&mut container) {
        Ok((data, _)) => {
            identity = xbe::read_certificate(&data).ok().map(|cert| XbeIdentity {
                title_id: format!("{:08X}", cert.title_id),
                region: cert.region_string(),
                version: format!("{:08X}", cert.version),
                title: cert.title(),
            });
            if identity.is_none() {
                problems.push("default.xbe has no readable certificate.".into());
            }
            title_image =
                xbe::read_image(&data, xbe::ImageType::Title).and_then(|xpr| xboxkit::xpr::convert_to_image(&xpr));
        }
        Err(e) => problems.push(format!("Unable to read default.xbe ({e}).")),
    }

    let mut files = Vec::new();
    if let Err(e) = xdvdfs::walk(&mut container, true, |_, entry| {
        if !entry.is_dir() {
            files.push((entry.path(), entry.size as u64));
        }
        Ok(Walk::Continue)
    }) {
        problems.push(format!("Unable to read the whole file list ({e})."));
    }
    files.sort_by_key(|(p, _)| p.to_lowercase());

    Ok(ImageInfo {
        path: path.to_path_buf(),
        kind,
        slices,
        total_sectors: container.total_sectors(),
        base_sector: container.xgd().base_sector,
        xbe: identity,
        title_image,
        files,
        problems,
    })
}

/// Split parts should be numbered 1, 2, 3... with none missing.
fn slice_gaps(slices: &[(PathBuf, u64)]) -> Vec<String> {
    let numbers: Vec<u32> = slices
        .iter()
        .filter_map(|(p, _)| {
            let stem = p.file_stem()?.to_str()?;
            stem.rsplit_once('.')?.1.parse().ok()
        })
        .collect();
    if numbers.len() < 2 && slices.len() < 2 {
        return Vec::new();
    }
    let mut problems = Vec::new();
    for (expected, &n) in (1..).zip(&numbers) {
        if n != expected {
            problems.push(format!("Split part {expected} is missing."));
            break;
        }
    }
    if let Some((p, 0)) = slices.iter().find(|(_, s)| *s == 0) {
        problems.push(format!("'{}' is empty.", p.display()));
    }
    problems
}

#[derive(Debug, Clone, Default)]
pub struct VerifyReport {
    pub sectors: u32,
    /// The first unreadable sectors (at most [`MAX_LISTED_BAD`]).
    pub unreadable: Vec<u32>,
    pub unreadable_count: u32,
    /// CRC32 of every sector in order: for an unmodified dump this is the ISO's checksum.
    pub crc32: u32,
    pub cancelled: bool,
}

impl VerifyReport {
    pub fn ok(&self) -> bool {
        self.unreadable_count == 0 && !self.cancelled
    }

    pub fn crc_string(&self) -> String {
        format!("{:08X}", self.crc32)
    }
}

/// Reads every sector, collecting unreadable ones and the CRC32 of the whole image.
pub fn verify(path: &Path, progress: &mut dyn FnMut(f32), cancel: &AtomicBool) -> Result<VerifyReport, String> {
    let mut container = open(path)?;
    let total = container.total_sectors();
    let mut report = VerifyReport { sectors: total, ..Default::default() };
    let mut hasher = crc32fast::Hasher::new();
    let mut buffer: Sector = [0; SECTOR_SIZE];
    for sector in 0..total {
        if sector % 4096 == 0 {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                break;
            }
            progress(sector as f32 / total.max(1) as f32);
        }
        match container.read_sector(sector, &mut buffer) {
            Ok(true) => hasher.update(&buffer),
            _ => {
                report.unreadable_count += 1;
                if report.unreadable.len() < MAX_LISTED_BAD {
                    report.unreadable.push(sector);
                }
                hasher.update(&[0; SECTOR_SIZE]);
            }
        }
    }
    progress(1.0);
    report.crc32 = hasher.finalize();
    Ok(report)
}

/// The list's "ISO Checksum" for an input: the CRC32 of an .iso's bytes, or the CRC an archive
/// records for its ISO. CCI images are refused: they are usually scrubbed, so their CRC would
/// not match the original dump.
pub fn source_crc(path: &Path, progress: &mut dyn FnMut(f32), cancel: &AtomicBool) -> Result<u32, String> {
    match extension_lower(path).as_str() {
        ".iso" => {
            let slices = slices_from_file(path);
            let total: u64 = slices.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
            let mut hasher = crc32fast::Hasher::new();
            let mut buffer = vec![0u8; 4 << 20];
            let mut done = 0u64;
            for slice in &slices {
                let mut file =
                    std::fs::File::open(slice).map_err(|e| format!("Unable to read '{}': {e}", slice.display()))?;
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("Cancelled.".into());
                    }
                    let n = file.read(&mut buffer).map_err(|e| format!("Unable to read '{}': {e}", slice.display()))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buffer[..n]);
                    done += n as u64;
                    progress(done as f32 / total.max(1) as f32);
                }
            }
            Ok(hasher.finalize())
        }
        ".cci" | ".cso" => {
            Err("CCI images are usually scrubbed, so their CRC would not match the original ISO.".into())
        }
        _ => {
            let entries = archive::list_iso_entries(path).map_err(|e| format!("Unable to read the archive ({e})."))?;
            let entry = entries.first().ok_or("The archive contains no ISO file.")?;
            entry.crc.ok_or_else(|| "The archive does not record a CRC for its ISO.".into())
        }
    }
}

/// The image files a Process run wrote into an output folder (the first part of each).
pub fn output_images(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut images: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| matches!(extension_lower(p).as_str(), ".iso" | ".cci"))
        .filter(|p| {
            // Keep `Game.cci` and `Game.1.cci`; skip `.2`, `.3`... parts.
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            match stem.rsplit_once('.') {
                Some((_, n)) if n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()) => n == "1",
                _ => true,
            }
        })
        .collect();
    images.sort();
    images
}
