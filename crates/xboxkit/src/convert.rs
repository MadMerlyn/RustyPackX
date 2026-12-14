//! Converting mounted images to ISO or CCI, plus checksum and compare.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use sha2::{Digest, Sha256};

use crate::slices::slice_path;
use crate::{Container, Progress, Result, SECTOR_SIZE, Sector, lz4, round_up, xdvdfs};

const WRITE_BUFFER: usize = 4 << 20;
const CCI_HEADER_SIZE: u64 = 32;
const CCI_INDEX_ALIGNMENT: u8 = 2;
const CCI_BATCH: usize = 2048;

/// How sectors are copied from the source image.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessingOptions {
    /// Drop the video partition that precedes the data partition on redump images.
    pub remove_video_partition: bool,
    /// Replace sectors that hold no filesystem data with zeros.
    pub scrub: bool,
    /// Stop after the last data sector.
    pub trim: bool,
}

/// Writes an image as one or more slices: `out.iso`, or `out.1.iso`, `out.2.iso`... when split.
pub(crate) struct SliceWriter {
    output: PathBuf,
    iteration: usize,
    file: Option<BufWriter<File>>,
    position: u64,
}

impl SliceWriter {
    pub(crate) fn new(output: &Path) -> Self {
        Self { output: output.to_path_buf(), iteration: 0, file: None, position: 0 }
    }

    pub(crate) fn position(&self) -> u64 {
        self.position
    }

    pub(crate) fn begin(&mut self) -> Result<&mut BufWriter<File>> {
        let file = File::create(&self.output)?;
        self.position = 0;
        Ok(self.file.insert(BufWriter::with_capacity(WRITE_BUFFER, file)))
    }

    fn file(&mut self) -> &mut BufWriter<File> {
        self.file.as_mut().expect("slice not started")
    }

    pub(crate) fn write(&mut self, data: &[u8]) -> Result<()> {
        self.file().write_all(data)?;
        self.position += data.len() as u64;
        Ok(())
    }

    /// Closes the current slice, renaming it to `.N` if the image is split.
    pub(crate) fn finish(&mut self, splitting: bool) -> Result<()> {
        if let Some(mut file) = self.file.take() {
            file.flush()?;
        }
        if splitting || self.iteration > 0 {
            let dest = slice_path(&self.output, self.iteration + 1);
            if dest.exists() {
                fs::remove_file(&dest)?;
            }
            fs::rename(&self.output, &dest)?;
        }
        self.iteration += 1;
        Ok(())
    }
}

/// Resolves the sector range and data sector map for a conversion.
fn plan(container: &mut Container, options: ProcessingOptions) -> Result<(HashSet<u32>, u32, u32)> {
    let mut data_sectors = xdvdfs::data_sectors(container)?;
    let base = container.xgd().base_sector;
    let start = if options.remove_video_partition {
        base
    } else {
        data_sectors.extend(0..base);
        0
    };
    let total = if options.trim {
        let last = data_sectors.iter().copied().max().unwrap_or(0) as u64 + 1;
        (round_up(last, 2) as u32).min(container.total_sectors())
    } else {
        container.total_sectors()
    };
    Ok((data_sectors, start, total))
}

fn read_or_scrub(
    container: &mut Container,
    sector: u32,
    scrub: bool,
    data_sectors: &HashSet<u32>,
    buf: &mut Sector,
) -> Result<()> {
    if scrub && !data_sectors.contains(&sector) {
        buf.fill(0);
        return Ok(());
    }
    if !container.read_sector(sector, buf)? {
        return Err(crate::Error::Format(format!("Unable to read sector {sector}.")));
    }
    Ok(())
}

/// Converts a mounted image to (optionally split) ISO.
/// A `split_point` of 0 disables splitting.
pub fn convert_to_iso(
    container: &mut Container,
    options: ProcessingOptions,
    output: &Path,
    split_point: u64,
    progress: &mut Progress,
) -> Result<()> {
    progress.report(0.0);
    let (data_sectors, start, total) = plan(container, options)?;
    let mut writer = SliceWriter::new(output);
    let mut buf = [0u8; SECTOR_SIZE];
    let mut current = start;

    while current < total {
        writer.begin()?;
        let mut splitting = false;
        while current < total {
            if split_point > 0 && writer.position + SECTOR_SIZE as u64 > split_point {
                splitting = true;
                break;
            }
            read_or_scrub(container, current, options.scrub, &data_sectors, &mut buf)?;
            writer.write(&buf)?;
            current += 1;
            if current.is_multiple_of(256) {
                progress.check_cancel()?;
                progress.report((current - start) as f32 / (total - start) as f32);
            }
        }
        writer.finish(splitting)?;
    }
    progress.report(1.0);
    Ok(())
}

/// Compresses one sector into a CCI block. Returns the block and whether it is LZ4 compressed.
pub(crate) fn cci_block(sector: &[u8]) -> (Vec<u8>, bool) {
    let mut compressed = [0u8; SECTOR_SIZE];
    let multiple = 1usize << CCI_INDEX_ALIGNMENT;
    let size = lz4::compress_hc12(sector, &mut compressed);
    if size > 0 && size < SECTOR_SIZE - (4 + multiple) {
        let padding = (size + 1).div_ceil(multiple) * multiple - (size + 1);
        let mut block = Vec::with_capacity(1 + size + padding);
        block.push(padding as u8);
        block.extend_from_slice(&compressed[..size]);
        block.resize(1 + size + padding, 0);
        (block, true)
    } else {
        (sector.to_vec(), false)
    }
}

/// Builds CCI slices from a stream of sectors.
pub(crate) struct CciWriter {
    slices: SliceWriter,
    index: Vec<(u32, bool)>,
    uncompressed: u64,
}

impl CciWriter {
    pub(crate) fn new(output: &Path) -> Self {
        Self { slices: SliceWriter::new(output), index: Vec::new(), uncompressed: 0 }
    }

    pub(crate) fn begin(&mut self) -> Result<()> {
        self.slices.begin()?;
        self.index.clear();
        self.uncompressed = 0;
        let mut header = Vec::with_capacity(CCI_HEADER_SIZE as usize);
        header.extend_from_slice(&0x4D49_4343u32.to_le_bytes());
        header.extend_from_slice(&(CCI_HEADER_SIZE as u32).to_le_bytes());
        header.extend_from_slice(&0u64.to_le_bytes()); // uncompressed size, patched later
        header.extend_from_slice(&0u64.to_le_bytes()); // index offset, patched later
        header.extend_from_slice(&(SECTOR_SIZE as u32).to_le_bytes());
        header.push(1); // version
        header.push(CCI_INDEX_ALIGNMENT);
        header.extend_from_slice(&0u16.to_le_bytes());
        self.slices.write(&header)
    }

    pub(crate) fn position(&self) -> u64 {
        self.slices.position
    }

    pub(crate) fn index_len(&self) -> u64 {
        self.index.len() as u64
    }

    pub(crate) fn push(&mut self, block: &[u8], compressed: bool) -> Result<()> {
        self.slices.write(block)?;
        self.index.push((block.len() as u32, compressed));
        self.uncompressed += SECTOR_SIZE as u64;
        Ok(())
    }

    /// Writes the index table, patches the header and closes the slice.
    pub(crate) fn finish(&mut self, splitting: bool) -> Result<()> {
        let index_offset = self.slices.position;
        let mut table = Vec::with_capacity((self.index.len() + 1) * 4);
        let mut position = CCI_HEADER_SIZE;
        for &(len, compressed) in &self.index {
            let value = (position >> CCI_INDEX_ALIGNMENT) as u32 | if compressed { 0x8000_0000 } else { 0 };
            table.extend_from_slice(&value.to_le_bytes());
            position += len as u64;
        }
        table.extend_from_slice(&((position >> CCI_INDEX_ALIGNMENT) as u32).to_le_bytes());
        self.slices.write(&table)?;

        let file = self.slices.file();
        file.seek(SeekFrom::Start(8))?;
        file.write_all(&self.uncompressed.to_le_bytes())?;
        file.write_all(&index_offset.to_le_bytes())?;
        self.slices.finish(splitting)
    }
}

/// How the CCI writer estimates the slice size when deciding to split.
#[derive(Clone, Copy)]
pub(crate) enum CciSplitRule {
    /// XboxToolkit `ConvertContainerToCCI`: position + 8 bytes per index entry + this block.
    Container,
    /// XboxToolkit `ConvertFolderToCCI`: position + 4 bytes per index entry + a full sector.
    Folder,
}

/// Writes sectors `start..total` as CCI, compressing batches in parallel.
/// Progress is reported as `progress_base + progress_scale * fraction`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_cci_stream(
    output: &Path,
    start: u32,
    total: u32,
    split_point: u64,
    rule: CciSplitRule,
    mut read: impl FnMut(u32, &mut Sector) -> Result<()>,
    progress: &mut Progress,
    progress_base: f32,
    progress_scale: f32,
) -> Result<()> {
    let mut writer = CciWriter::new(output);
    let mut current = start;
    let mut pending: std::collections::VecDeque<(Vec<u8>, bool)> = Default::default();
    let mut sectors: Vec<Sector> = Vec::with_capacity(CCI_BATCH);

    while current < total || !pending.is_empty() {
        writer.begin()?;
        let mut splitting = false;
        loop {
            if pending.is_empty() {
                if current >= total {
                    break;
                }
                // Read a batch sequentially, then compress it in parallel.
                sectors.clear();
                let batch_end = (current as u64 + CCI_BATCH as u64).min(total as u64) as u32;
                for sector in current..batch_end {
                    let mut buf = [0u8; SECTOR_SIZE];
                    read(sector, &mut buf)?;
                    sectors.push(buf);
                }
                current = batch_end;
                pending.extend(sectors.par_iter().map(|s| cci_block(s)).collect::<Vec<_>>());
                progress.check_cancel()?;
                progress.report(progress_base + progress_scale * (current - start) as f32 / (total - start) as f32);
            }
            let (block, compressed) = pending.front().unwrap();
            let estimated = match rule {
                CciSplitRule::Container => writer.position() + writer.index_len() * 8 + block.len() as u64,
                CciSplitRule::Folder => writer.position() + writer.index_len() * 4 + SECTOR_SIZE as u64,
            };
            if split_point > 0 && estimated > split_point {
                splitting = true;
                break;
            }
            writer.push(block, *compressed)?;
            pending.pop_front();
        }
        writer.finish(splitting)?;
    }
    Ok(())
}

/// Converts a mounted image to (optionally split) CCI. A `split_point` of 0 disables splitting.
pub fn convert_to_cci(
    container: &mut Container,
    options: ProcessingOptions,
    output: &Path,
    split_point: u64,
    progress: &mut Progress,
) -> Result<()> {
    progress.report(0.0);
    let (data_sectors, start, total) = plan(container, options)?;
    write_cci_stream(
        output,
        start,
        total,
        split_point,
        CciSplitRule::Container,
        |sector, buf| read_or_scrub(container, sector, options.scrub, &data_sectors, buf),
        progress,
        0.0,
        1.0,
    )?;
    progress.report(1.0);
    Ok(())
}

/// SHA-256 over every sector of the image, as uppercase hex.
pub fn checksum(container: &mut Container, progress: &mut Progress) -> Result<String> {
    progress.report(0.0);
    let total = container.total_sectors();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; SECTOR_SIZE];
    for sector in 0..total {
        if container.read_sector(sector, &mut buf)? {
            hasher.update(buf);
        }
        if sector.is_multiple_of(256) {
            progress.check_cancel()?;
            progress.report(sector as f32 / total as f32);
        }
    }
    progress.report(1.0);
    Ok(hex_upper(&hasher.finalize()))
}

pub(crate) fn hex_upper(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn data_sector_hash(container: &mut Container, progress: &mut Progress, offset: f32) -> Result<(String, Vec<u32>)> {
    let mut sectors: Vec<u32> = xdvdfs::data_sectors(container)?.into_iter().collect();
    sectors.sort_unstable();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; SECTOR_SIZE];
    for (i, &sector) in sectors.iter().enumerate() {
        if container.read_sector(sector, &mut buf)? {
            hasher.update(buf);
        }
        if i.is_multiple_of(256) {
            progress.report(offset + i as f32 / sectors.len() as f32 * 0.5);
        }
    }
    Ok((hex_upper(&hasher.finalize()), sectors))
}

/// Compares the filesystem data sectors of two images, logging the result.
pub fn compare(first: &mut Container, second: &mut Container, log: &mut dyn FnMut(&str), progress: &mut Progress) {
    let result = (|| -> Result<()> {
        let (x1, x2) = (*first.xgd(), *second.xgd());
        if x1.base_sector > 0 {
            log("First contains a video partition, compare will ignore those sectors.");
        }
        if x2.base_sector > 0 {
            log("Second contains a video partition, compare will ignore those sectors.");
        }
        if first.total_sectors().wrapping_sub(x1.base_sector) != second.total_sectors().wrapping_sub(x2.base_sector) {
            log("Expected sector counts do not match, assuming image could be trimmed.");
        }
        log("");
        log("Getting data sectors hash for first...");
        log("Calculating data sector hashes for first...");
        let (hash1, sectors1) = data_sector_hash(first, progress, 0.0)?;
        log("Getting data sectors hash for second...");
        log("Calculating data sector hash for second...");
        let (hash2, sectors2) = data_sector_hash(second, progress, 0.5)?;
        log(if hash1 == hash2 { "Data sectors match." } else { "Data sectors do not match." });
        log("");
        let range = |s: &[u32]| format!("{} - {}", s.first().unwrap_or(&0), s.last().unwrap_or(&0));
        log(&format!("First image data sectors range: {}", range(&sectors1)));
        log(&format!("Second image data sectors range: {}", range(&sectors2)));
        log("");
        Ok(())
    })();
    if let Err(e) = result {
        log(&format!("Error during comparison: {e}"));
    }
}
