//! Mounting ISO and CCI images (including split `.1`/`.2` slices) as a flat array of sectors.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use crate::{
    Error, Result, SECTOR_SIZE, Sector, XGD_IMAGE_MAGIC, XGD_ISO_BASE_SECTOR, XGD_MAGIC_SECTOR_XDKI,
    XGD_MAGIC_SECTOR_XGD1, XGD_MAGIC_SECTOR_XGD2, XGD_MAGIC_SECTOR_XGD3, format_err, le_u32, lz4, slices_from_file,
};

const CCI_MAGIC: u32 = 0x4D49_4343; // "CCIM"
const READ_BUFFER: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    Iso,
    Cci,
}

impl ContainerKind {
    /// Detects the container type from the file extension, as XboxToolkit does.
    pub fn detect(path: &Path) -> Option<Self> {
        if !path.is_file() {
            return None;
        }
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "iso" => Some(Self::Iso),
            "cci" => Some(Self::Cci),
            _ => None,
        }
    }
}

/// Location of the XDVDFS filesystem inside the image.
#[derive(Debug, Clone, Copy)]
pub struct XgdInfo {
    /// First sector of the data partition (non-zero when a video partition is present).
    pub base_sector: u32,
    pub root_dir_sector: u32,
    pub root_dir_size: u32,
    /// Windows FILETIME of image creation.
    pub creation_file_time: i64,
}

struct SliceReader {
    reader: BufReader<File>,
    position: u64,
    start_sector: u64,
    end_sector: u64, // inclusive
}

impl SliceReader {
    fn open(path: &Path, start_sector: u64, sectors: u64) -> Result<Self> {
        let file = File::open(path)?;
        Ok(Self {
            reader: BufReader::with_capacity(READ_BUFFER, file),
            position: 0,
            start_sector,
            end_sector: (start_sector + sectors).wrapping_sub(1),
        })
    }

    fn contains(&self, sector: u64) -> bool {
        sector >= self.start_sector && sector <= self.end_sector && self.end_sector >= self.start_sector
    }

    fn seek(&mut self, position: u64) -> Result<()> {
        if position != self.position {
            let delta = position as i64 - self.position as i64;
            if delta.unsigned_abs() < READ_BUFFER as u64 {
                self.reader.seek_relative(delta)?;
            } else {
                self.reader.seek(SeekFrom::Start(position))?;
            }
            self.position = position;
        }
        Ok(())
    }

    /// Reads up to `buf.len()` bytes, returning how many were read.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let mut total = 0;
        while total < buf.len() {
            let n = self.reader.read(&mut buf[total..])?;
            if n == 0 {
                break;
            }
            total += n;
        }
        self.position += total as u64;
        Ok(total)
    }
}

struct CciSlice {
    slice: SliceReader,
    /// Raw index entries (one per sector plus the end marker).
    index: Vec<u32>,
    alignment: u8,
}

impl CciSlice {
    fn entry(&self, i: usize) -> (u64, bool) {
        let raw = self.index[i];
        (((raw & 0x7FFF_FFFF) as u64) << self.alignment, raw & 0x8000_0000 != 0)
    }
}

enum Decoder {
    Iso(Vec<SliceReader>),
    Cci(Vec<CciSlice>),
}

/// A mounted Xbox disc image.
pub struct Container {
    kind: ContainerKind,
    decoder: Decoder,
    total_sectors: u32,
    xgd: XgdInfo,
    block: Vec<u8>,
}

impl Container {
    /// Opens an image, detecting ISO or CCI from its extension.
    pub fn open(path: &Path) -> Result<Self> {
        match ContainerKind::detect(path) {
            Some(kind) => Self::open_as(path, kind),
            None => format_err("Unable to detect container type."),
        }
    }

    /// Opens an image as the given type regardless of its extension.
    pub fn open_as(path: &Path, kind: ContainerKind) -> Result<Self> {
        let slices = slices_from_file(path);
        let decoder = match kind {
            ContainerKind::Iso => {
                let mut readers = Vec::new();
                let mut sector_count = 0u64;
                for slice in &slices {
                    let sectors = std::fs::metadata(slice)?.len() / SECTOR_SIZE as u64;
                    readers.push(SliceReader::open(slice, sector_count, sectors)?);
                    sector_count += sectors;
                }
                Decoder::Iso(readers)
            }
            ContainerKind::Cci => {
                let mut readers = Vec::new();
                let mut sector_count = 0u64;
                for slice in &slices {
                    let (cci, sectors) = open_cci_slice(slice, sector_count)?;
                    readers.push(cci);
                    sector_count += sectors;
                }
                Decoder::Cci(readers)
            }
        };
        let total_sectors = match &decoder {
            Decoder::Iso(s) => s.iter().map(|s| s.end_sector.wrapping_add(1)).max(),
            Decoder::Cci(s) => s.iter().map(|s| s.slice.end_sector.wrapping_add(1)).max(),
        }
        .unwrap_or(0) as u32;

        let mut container = Self {
            kind,
            decoder,
            total_sectors,
            xgd: XgdInfo { base_sector: 0, root_dir_sector: 0, root_dir_size: 0, creation_file_time: 0 },
            block: vec![0; SECTOR_SIZE + 1],
        };
        container.xgd = container.detect_xgd()?;
        Ok(container)
    }

    pub fn kind(&self) -> ContainerKind {
        self.kind
    }

    pub fn xgd(&self) -> &XgdInfo {
        &self.xgd
    }

    pub fn total_sectors(&self) -> u32 {
        self.total_sectors
    }

    /// Finds the XDVDFS volume descriptor at each known XGD layout position.
    fn detect_xgd(&mut self) -> Result<XgdInfo> {
        let mut sector = [0u8; SECTOR_SIZE];
        for magic_sector in [XGD_MAGIC_SECTOR_XDKI, XGD_MAGIC_SECTOR_XGD1, XGD_MAGIC_SECTOR_XGD3, XGD_MAGIC_SECTOR_XGD2]
        {
            if self.total_sectors < magic_sector || !self.read_sector(magic_sector, &mut sector)? {
                continue;
            }
            if &sector[0..20] == XGD_IMAGE_MAGIC && &sector[0x7EC..0x800] == XGD_IMAGE_MAGIC {
                return Ok(XgdInfo {
                    base_sector: magic_sector - XGD_ISO_BASE_SECTOR,
                    root_dir_sector: le_u32(&sector, 20),
                    root_dir_size: le_u32(&sector, 24),
                    creation_file_time: i64::from_le_bytes(sector[28..36].try_into().unwrap()),
                });
            }
        }
        format_err("Unable to find XGD header, not an Xbox disc image.")
    }

    /// Reads one sector. Returns `false` if the sector is outside the image or truncated.
    pub fn read_sector(&mut self, sector: u32, out: &mut Sector) -> Result<bool> {
        let sector = sector as u64;
        match &mut self.decoder {
            Decoder::Iso(slices) => {
                let Some(slice) = slices.iter_mut().find(|s| s.contains(sector)) else {
                    return Ok(false);
                };
                slice.seek((sector - slice.start_sector) * SECTOR_SIZE as u64)?;
                Ok(slice.read(out)? == SECTOR_SIZE)
            }
            Decoder::Cci(slices) => {
                let Some(cci) = slices.iter_mut().find(|s| s.slice.contains(sector)) else {
                    return Ok(false);
                };
                let i = (sector - cci.slice.start_sector) as usize;
                let (position, compressed) = cci.entry(i);
                let (next, _) = cci.entry(i + 1);
                let size = next.saturating_sub(position) as usize;
                cci.slice.seek(position)?;
                if size != SECTOR_SIZE || compressed {
                    if size == 0 || size > self.block.len() {
                        return Ok(false);
                    }
                    let block = &mut self.block[..size];
                    if cci.slice.read(block)? != size {
                        return Ok(false);
                    }
                    let padding = block[0] as usize;
                    if padding + 1 > size {
                        return Ok(false);
                    }
                    out.fill(0);
                    Ok(lz4::decompress(&block[1..size - padding], out).is_some())
                } else {
                    Ok(cci.slice.read(out)? == SECTOR_SIZE)
                }
            }
        }
    }

    /// Reads `size` bytes starting at an absolute sector.
    pub fn read_extent(&mut self, sector: u32, size: u32) -> Result<Vec<u8>> {
        let mut data = vec![0u8; size as usize];
        let mut buf = [0u8; SECTOR_SIZE];
        for (i, chunk) in data.chunks_mut(SECTOR_SIZE).enumerate() {
            if !self.read_sector(sector + i as u32, &mut buf)? {
                return Err(Error::Format(format!("Unable to read sector {}.", sector + i as u32)));
            }
            chunk.copy_from_slice(&buf[..chunk.len()]);
        }
        Ok(data)
    }
}

fn open_cci_slice(path: &Path, start_sector: u64) -> Result<(CciSlice, u64)> {
    let mut file = BufReader::new(File::open(path)?);
    let mut header = [0u8; 32];
    file.read_exact(&mut header)?;
    if le_u32(&header, 0) != CCI_MAGIC {
        return format_err("Invalid magic value in cci header.");
    }
    if le_u32(&header, 4) != 32 {
        return format_err("Invalid header size in cci header.");
    }
    let uncompressed_size = u64::from_le_bytes(header[8..16].try_into().unwrap());
    let index_offset = u64::from_le_bytes(header[16..24].try_into().unwrap());
    let block_size = le_u32(&header, 24);
    if block_size != 2048 {
        return format_err("Invalid block size in cci header.");
    }
    if header[28] != 1 {
        return format_err("Invalid version in cci header.");
    }
    let alignment = header[29];
    if alignment != 2 {
        return format_err("Invalid index alignment in cci header.");
    }
    let sectors = uncompressed_size / block_size as u64;
    file.seek(SeekFrom::Start(index_offset))?;
    let mut raw = vec![0u8; (sectors as usize + 1) * 4];
    file.read_exact(&mut raw)?;
    let index = raw.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
    let slice = SliceReader::open(path, start_sector, sectors)?;
    Ok((CciSlice { slice, index, alignment }, sectors))
}
