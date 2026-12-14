//! Building an Original Xbox XISO (or CCI) from a folder, matching XboxToolkit's layout:
//! root directory fixed at sector 0x108, then subdirectory tables, then file data.
//!
//! Unlike XboxToolkit this streams file data instead of holding the whole image in memory.

use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::convert::{CciSplitRule, SliceWriter, write_cci_stream};
use crate::{
    Error, Progress, Result, SECTOR_SIZE, XGD_IMAGE_MAGIC, XGD_ISO_BASE_SECTOR, XISO_FILE_MODULUS, XISO_PAD_BYTE,
    XISO_ROOT_DIRECTORY_SECTOR, ascii_bytes, cmp_ordinal_ignore_case, round_up,
};

const MAGIC_SECTOR: u32 = XGD_ISO_BASE_SECTOR;
const SECTOR: u32 = SECTOR_SIZE as u32;

struct FileEntry {
    /// `/` separated path relative to the input folder.
    relative: String,
    full: PathBuf,
    size: u32,
    sector: u32,
}

struct DirEntry {
    relative: String,
    files: Vec<usize>,
    subdirs: Vec<DirEntry>,
    /// Size of the directory table in bytes (not sector rounded).
    size: u32,
    sector: u32,
}

fn file_name(relative: &str) -> &str {
    relative.rsplit('/').next().unwrap_or(relative)
}

fn parent_dir(relative: &str) -> &str {
    relative.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() { name.to_string() } else { format!("{parent}/{name}") }
}

/// Lists the folder tree in filesystem order (files, then subdirectories, per directory).
fn build_tree(base: &Path, relative: &str, files: &mut Vec<FileEntry>) -> Result<DirEntry> {
    let full = if relative.is_empty() { base.to_path_buf() } else { base.join(relative) };
    let mut dir =
        DirEntry { relative: relative.to_string(), files: Vec::new(), subdirs: Vec::new(), size: 0, sector: 0 };
    let mut subdir_names = Vec::new();
    for entry in fs::read_dir(&full)? {
        let entry = entry?;
        let meta = fs::metadata(entry.path())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if meta.is_dir() {
            subdir_names.push(name);
        } else if meta.is_file() {
            let size = u32::try_from(meta.len()).map_err(|_| {
                Error::Format(format!("'{}' is larger than 4 GiB, which XDVDFS cannot store.", entry.path().display()))
            })?;
            dir.files.push(files.len());
            files.push(FileEntry { relative: join(relative, &name), full: entry.path(), size, sector: 0 });
        }
    }
    for name in subdir_names {
        dir.subdirs.push(build_tree(base, &join(relative, &name), files)?);
    }
    Ok(dir)
}

fn entry_size(name: &str) -> u32 {
    (14 + ascii_bytes(name).len() as u32 + 3) & !3
}

/// Computes table sizes bottom-up; entries never straddle a sector boundary.
fn compute_sizes(dir: &mut DirEntry, files: &[FileEntry]) {
    for sub in &mut dir.subdirs {
        compute_sizes(sub, files);
    }
    let names = dir
        .files
        .iter()
        .map(|&f| file_name(&files[f].relative))
        .chain(dir.subdirs.iter().map(|d| file_name(&d.relative)))
        .filter(|n| !n.is_empty());
    let mut total = 0u32;
    for name in names {
        let size = entry_size(name);
        if (total + size) / SECTOR > total / SECTOR {
            total = round_up(total as u64, SECTOR as u64) as u32;
        }
        total += size;
    }
    dir.size = total;
}

/// Pre-order allocation of subdirectory tables, starting after the root table.
fn allocate_dirs(dir: &mut DirEntry, next: &mut u32, is_root: bool) {
    if !is_root {
        dir.sector = *next;
        *next += dir.size.div_ceil(SECTOR);
    }
    for sub in &mut dir.subdirs {
        allocate_dirs(sub, next, false);
    }
}

fn collect_files_tree_order(dir: &DirEntry, out: &mut Vec<usize>) {
    out.extend(&dir.files);
    for sub in &dir.subdirs {
        collect_files_tree_order(sub, out);
    }
}

struct TreeEntry<'a> {
    is_dir: bool,
    name: &'a str,
    sector: u32,
    size: u32,
}

/// Serialises each directory table as a balanced binary tree sorted by name.
fn build_tables(dir: &DirEntry, files: &[FileEntry], out: &mut Vec<(u32, Vec<u8>)>) -> Result<()> {
    let mut entries: Vec<TreeEntry> = dir
        .files
        .iter()
        .map(|&f| &files[f])
        .filter(|f| !file_name(&f.relative).is_empty())
        .map(|f| TreeEntry { is_dir: false, name: file_name(&f.relative), sector: f.sector, size: f.size })
        .collect();
    for sub in &dir.subdirs {
        build_tables(sub, files, out)?;
        let name = file_name(&sub.relative);
        if !name.is_empty() {
            let size = round_up(sub.size as u64, SECTOR as u64) as u32;
            entries.push(TreeEntry { is_dir: true, name, sector: sub.sector, size });
        }
    }
    entries.sort_by(|a, b| cmp_ordinal_ignore_case(a.name, b.name));

    let mut data = vec![XISO_PAD_BYTE; round_up(dir.size as u64, SECTOR as u64) as usize];
    let mut offset = 0u32;
    if !entries.is_empty() {
        write_tree(&entries, &mut data, &mut offset, 0, entries.len() as i32 - 1)?;
    }
    out.push((dir.sector, data));
    Ok(())
}

fn write_tree(entries: &[TreeEntry], data: &mut [u8], offset: &mut u32, start: i32, end: i32) -> Result<()> {
    if start > end {
        return Ok(());
    }
    let mid = (start + end) / 2;
    let entry = &entries[mid as usize];
    let name = ascii_bytes(entry.name);
    if name.is_empty() || name.len() > 255 {
        return Err(Error::Format(format!("Directory entry name has invalid length: {}", name.len())));
    }
    let data_size = 14 + name.len() as u32;
    let size = (data_size + 3) & !3;
    let current = *offset as usize;
    *offset += size;

    let mut left = 0u16;
    let mut right = 0u16;
    if start < mid {
        left = (*offset / 4) as u16;
        write_tree(entries, data, offset, start, mid - 1)?;
    }
    if mid < end {
        right = (*offset / 4) as u16;
        write_tree(entries, data, offset, mid + 1, end)?;
    }

    let record = &mut data[current..current + size as usize];
    record[0..2].copy_from_slice(&left.to_le_bytes());
    record[2..4].copy_from_slice(&right.to_le_bytes());
    record[4..8].copy_from_slice(&entry.sector.to_le_bytes());
    record[8..12].copy_from_slice(&entry.size.to_le_bytes());
    record[12] = if entry.is_dir { 0x10 } else { 0x20 };
    record[13] = name.len() as u8;
    record[14..14 + name.len()].copy_from_slice(&name);
    record[data_size as usize..].fill(XISO_PAD_BYTE);
    Ok(())
}

fn file_time_now() -> i64 {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    (unix.as_secs() as i64 + 11_644_473_600) * 10_000_000 + (unix.subsec_nanos() / 100) as i64
}

fn xgd_header(root_sector: u32, root_size: u32) -> [u8; SECTOR_SIZE] {
    let mut sector = [0u8; SECTOR_SIZE];
    sector[0..20].copy_from_slice(XGD_IMAGE_MAGIC);
    sector[20..24].copy_from_slice(&root_sector.to_le_bytes());
    sector[24..28].copy_from_slice(&root_size.to_le_bytes());
    sector[28..36].copy_from_slice(&file_time_now().to_le_bytes());
    sector[0x7EC..0x800].copy_from_slice(XGD_IMAGE_MAGIC);
    sector
}

/// ECMA-119 primary + terminator volume descriptors at sectors 0x10 / 0x11, as written by
/// extract-xiso and XboxToolkit 1.3.2 (the version Repackinator ships with).
fn volume_descriptors(total_sectors: u32) -> ([u8; SECTOR_SIZE], [u8; SECTOR_SIZE]) {
    let mut primary = [0u8; SECTOR_SIZE];
    primary[0] = 0x01;
    primary[1..6].copy_from_slice(b"CD001");
    primary[6] = 0x01;
    primary[80..84].copy_from_slice(&total_sectors.to_le_bytes());
    primary[84..88].copy_from_slice(&total_sectors.to_be_bytes());
    primary[120..132].copy_from_slice(&[0x01, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x08, 0x08, 0x00]);
    primary[190..813].fill(b' ');
    for i in 0..4 {
        primary[813 + i * 16..829 + i * 16].copy_from_slice(b"0000000000000000");
    }
    primary[877] = 0x01;
    let mut terminator = [0u8; SECTOR_SIZE];
    terminator[0] = 0xFF;
    terminator[1..6].copy_from_slice(b"CD001");
    terminator[6] = 0x01;
    (primary, terminator)
}

const VOLUME_DESCRIPTOR_SECTOR: u32 = 0x10;

enum Source {
    Table(Vec<u8>),
    File(usize),
}

/// A laid out image: what goes in every sector.
struct Layout {
    files: Vec<FileEntry>,
    /// Non-empty extents sorted by sector.
    extents: Vec<(u32, u32, Source)>,
    root_size: u32,
    /// Next free sector after allocation.
    allocated: u32,
}

fn layout(input: &Path, sort_files: bool) -> Result<Layout> {
    if !input.is_dir() {
        return Err(Error::Format(format!("'{}' is not a folder.", input.display())));
    }
    let mut files = Vec::new();
    let mut root = build_tree(input, "", &mut files)?;
    compute_sizes(&mut root, &files);
    if root.size == 0 {
        return Err(Error::Format("Input folder is empty.".into()));
    }

    let root_sectors = root.size.div_ceil(SECTOR);
    root.sector = XISO_ROOT_DIRECTORY_SECTOR;
    let mut next = XISO_ROOT_DIRECTORY_SECTOR + root_sectors;
    allocate_dirs(&mut root, &mut next, true);

    let mut order = Vec::new();
    collect_files_tree_order(&root, &mut order);
    if sort_files {
        order.sort_by(|&a, &b| {
            let (a, b) = (&files[a].relative, &files[b].relative);
            cmp_ordinal_ignore_case(parent_dir(a), parent_dir(b))
                .then_with(|| cmp_ordinal_ignore_case(file_name(a), file_name(b)))
        });
    }
    for &f in &order {
        files[f].sector = next;
        next += files[f].size.div_ceil(SECTOR);
    }

    let mut tables = Vec::new();
    build_tables(&root, &files, &mut tables)?;
    let mut extents: Vec<(u32, u32, Source)> = tables
        .into_iter()
        .filter(|(_, data)| !data.is_empty())
        .map(|(sector, data)| (sector, (data.len() / SECTOR_SIZE) as u32, Source::Table(data)))
        .collect();
    extents.extend(
        files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.size > 0)
            .map(|(i, f)| (f.sector, f.size.div_ceil(SECTOR), Source::File(i))),
    );
    extents.sort_by_key(|e| e.0);
    Ok(Layout { files, extents, root_size: root.size, allocated: next })
}

/// Produces sector contents in ascending order.
struct SectorSource<'a> {
    layout: &'a Layout,
    header: [u8; SECTOR_SIZE],
    descriptors: Option<([u8; SECTOR_SIZE], [u8; SECTOR_SIZE])>,
    extent: usize,
    open: Option<(usize, BufReader<File>)>,
}

impl<'a> SectorSource<'a> {
    fn new(layout: &'a Layout, total_sectors: Option<u32>) -> Self {
        let header = xgd_header(XISO_ROOT_DIRECTORY_SECTOR, layout.root_size);
        let descriptors = total_sectors.map(volume_descriptors);
        Self { layout, header, descriptors, extent: 0, open: None }
    }

    fn sector(&mut self, sector: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<()> {
        if sector == MAGIC_SECTOR {
            buf.copy_from_slice(&self.header);
            return Ok(());
        }
        if let Some((primary, terminator)) = &self.descriptors {
            if sector == VOLUME_DESCRIPTOR_SECTOR {
                buf.copy_from_slice(primary);
                return Ok(());
            }
            if sector == VOLUME_DESCRIPTOR_SECTOR + 1 {
                buf.copy_from_slice(terminator);
                return Ok(());
            }
        }
        if sector < XISO_ROOT_DIRECTORY_SECTOR {
            buf.fill(0);
            return Ok(());
        }
        let extents = &self.layout.extents;
        while self.extent < extents.len() && extents[self.extent].0 + extents[self.extent].1 <= sector {
            self.extent += 1;
        }
        let Some((start, _, source)) = extents.get(self.extent).filter(|e| e.0 <= sector) else {
            buf.fill(XISO_PAD_BYTE);
            return Ok(());
        };
        let offset = (sector - start) as usize * SECTOR_SIZE;
        match source {
            Source::Table(data) => buf.copy_from_slice(&data[offset..offset + SECTOR_SIZE]),
            Source::File(index) => {
                if self.open.as_ref().map(|(i, _)| *i) != Some(*index) {
                    let file = File::open(&self.layout.files[*index].full)?;
                    self.open = Some((*index, BufReader::with_capacity(1 << 20, file)));
                }
                let reader = &mut self.open.as_mut().unwrap().1;
                let mut read = 0;
                while read < SECTOR_SIZE {
                    let n = reader.read(&mut buf[read..])?;
                    if n == 0 {
                        break;
                    }
                    read += n;
                }
                buf[read..].fill(XISO_PAD_BYTE);
            }
        }
        Ok(())
    }
}

/// Packs a folder into an (optionally split) Original Xbox XISO.
pub fn folder_to_iso(input: &Path, output: &Path, split_point: u64, progress: &mut Progress) -> Result<()> {
    progress.report(0.0);
    let layout = layout(input, false)?;
    progress.report(0.6);

    let last_mapped = layout.extents.last().map(|(s, n, _)| s + n.saturating_sub(1)).unwrap_or(0);
    let max_sector = last_mapped.max(MAGIC_SECTOR).max(layout.allocated);
    let padded_size = round_up((max_sector as u64 + 1) * SECTOR_SIZE as u64, XISO_FILE_MODULUS);
    let mut source = SectorSource::new(&layout, Some((padded_size / SECTOR_SIZE as u64) as u32));
    let mut slices = SliceWriter::new(output);
    let mut buf = [0u8; SECTOR_SIZE];
    let mut current = 0u32;

    while current <= max_sector {
        slices.begin()?;
        let mut splitting = false;
        while current <= max_sector {
            if split_point > 0 && slices.position() + SECTOR_SIZE as u64 > split_point {
                splitting = true;
                break;
            }
            source.sector(current, &mut buf)?;
            slices.write(&buf)?;
            current += 1;
            if current.is_multiple_of(256) {
                progress.check_cancel()?;
                progress.report(0.6 + 0.4 * current as f32 / (max_sector + 1) as f32);
            }
        }
        if !splitting {
            let padding = (XISO_FILE_MODULUS - slices.position() % XISO_FILE_MODULUS) % XISO_FILE_MODULUS;
            slices.write(&vec![XISO_PAD_BYTE; padding as usize])?;
        }
        slices.finish(splitting)?;
    }
    progress.report(1.0);
    Ok(())
}

/// Packs a folder into an (optionally split) CCI image.
pub fn folder_to_cci(input: &Path, output: &Path, split_point: u64, progress: &mut Progress) -> Result<()> {
    progress.report(0.0);
    let layout = layout(input, true)?;
    progress.report(0.6);

    let total = layout.allocated;
    let mut source = SectorSource::new(&layout, None);
    write_cci_stream(
        output,
        0,
        total,
        split_point,
        CciSplitRule::Folder,
        |sector, buf| source.sector(sector, buf),
        progress,
        0.6,
        0.4,
    )?;
    progress.report(1.0);
    Ok(())
}
