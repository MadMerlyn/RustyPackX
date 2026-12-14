//! XDVDFS directory tree traversal: listing, extraction, data sector maps and `default.xbe` lookup.

use std::collections::HashSet;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;

use crate::{Container, Error, Result, SECTOR_SIZE, XGD_ISO_BASE_SECTOR, ascii_lossy, le_u16, le_u32};

pub const ATTRIBUTE_DIRECTORY: u8 = 0x10;

/// A directory entry as stored on disc.
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    /// Parent directory path relative to the root, `/` separated (empty for the root).
    pub parent: String,
    /// Sector relative to the data partition (add `XgdInfo::base_sector` for absolute).
    pub sector: u32,
    pub size: u32,
    pub attributes: u8,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.attributes & ATTRIBUTE_DIRECTORY != 0
    }

    pub fn path(&self) -> String {
        if self.parent.is_empty() { self.name.clone() } else { format!("{}/{}", self.parent, self.name) }
    }

    pub fn sector_count(&self) -> u32 {
        self.size.div_ceil(SECTOR_SIZE as u32)
    }
}

/// What the walker should do after visiting an entry.
#[derive(PartialEq, Eq)]
pub enum Walk {
    Continue,
    Stop,
}

struct Node {
    data: std::rc::Rc<Vec<u8>>,
    offset: u16,
    path: String,
}

/// Walks the directory tree in the same order as XboxToolkit (entry, left subtree,
/// right subtree, with a directory's contents visited before its left sibling).
///
/// `descend` controls whether subdirectories are entered.
pub fn walk(
    container: &mut Container,
    descend: bool,
    mut visit: impl FnMut(&mut Container, &Entry) -> Result<Walk>,
) -> Result<()> {
    let xgd = *container.xgd();
    let root = container.read_extent(xgd.base_sector + xgd.root_dir_sector, xgd.root_dir_size)?;
    let mut stack = vec![Node { data: std::rc::Rc::new(root), offset: 0, path: String::new() }];

    while let Some(node) = stack.pop() {
        let data = &node.data;
        let entry_offset = node.offset as usize * 4;
        if entry_offset + 14 > data.len() {
            continue;
        }
        let header = &data[entry_offset..entry_offset + 14];
        if header.iter().all(|&b| b == 0xFF) || header.iter().all(|&b| b == 0) {
            continue;
        }
        let left = le_u16(header, 0);
        let right = le_u16(header, 2);
        let name_length = header[13] as usize;
        let name_offset = entry_offset + 14;
        if name_length == 0 || name_offset + name_length > data.len() {
            continue;
        }
        let entry = Entry {
            name: ascii_lossy(&data[name_offset..name_offset + name_length]),
            parent: node.path.clone(),
            sector: le_u32(header, 4),
            size: le_u32(header, 8),
            attributes: header[12],
        };

        if visit(container, &entry)? == Walk::Stop {
            return Ok(());
        }

        for child in [right, left] {
            if child != 0 && child != 0xFFFF && (child as usize * 4) < data.len() {
                stack.push(Node { data: node.data.clone(), offset: child, path: node.path.clone() });
            }
        }

        if descend && entry.is_dir() && entry.size > 0 {
            let dir = container.read_extent(xgd.base_sector + entry.sector, entry.size)?;
            stack.push(Node { data: std::rc::Rc::new(dir), offset: 0, path: entry.path() });
        }
    }
    Ok(())
}

/// Collects every sector that holds filesystem metadata or file data.
pub fn data_sectors(container: &mut Container) -> Result<HashSet<u32>> {
    let xgd = *container.xgd();
    let mut sectors = HashSet::new();
    sectors.insert(xgd.base_sector + XGD_ISO_BASE_SECTOR);
    sectors.insert(xgd.base_sector + XGD_ISO_BASE_SECTOR + 1);
    for i in 0..xgd.root_dir_size.div_ceil(SECTOR_SIZE as u32) {
        sectors.insert(xgd.base_sector + xgd.root_dir_sector + i);
    }
    walk(container, true, |_, entry| {
        if entry.size > 0 {
            let start = xgd.base_sector + entry.sector;
            sectors.extend(start..start + entry.sector_count());
        }
        Ok(Walk::Continue)
    })?;
    Ok(sectors)
}

/// Which console the boot executable targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerType {
    XboxOriginal,
    Xbox360,
}

/// Reads `default.xbe` (or `default.xex`) from the root directory.
pub fn read_default(container: &mut Container) -> Result<(Vec<u8>, ContainerType)> {
    let xgd = *container.xgd();
    let mut found = None;
    walk(container, false, |container, entry| {
        let name = entry.name.to_ascii_lowercase();
        let kind = match name.as_str() {
            "default.xbe" => ContainerType::XboxOriginal,
            "default.xex" => ContainerType::Xbox360,
            _ => return Ok(Walk::Continue),
        };
        found = Some((container.read_extent(xgd.base_sector + entry.sector, entry.size)?, kind));
        Ok(Walk::Stop)
    })?;
    found.ok_or_else(|| Error::Format("Unable to find default.xbe.".into()))
}

/// Rejects names that would escape the extraction folder.
fn safe_name(name: &str) -> bool {
    !(name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']))
}

/// Extracts the whole filesystem to `dest`, reporting each relative path.
pub fn extract_files(container: &mut Container, dest: &Path, mut on_file: impl FnMut(&str)) -> Result<()> {
    fs::create_dir_all(dest)?;
    let xgd = *container.xgd();
    let mut buf = [0u8; SECTOR_SIZE];
    walk(container, true, |container, entry| {
        if !safe_name(&entry.name) {
            return Err(Error::Format(format!("Refusing unsafe file name '{}'.", entry.name)));
        }
        let mut path = dest.to_path_buf();
        for part in entry.parent.split('/').filter(|p| !p.is_empty()) {
            path.push(part);
        }
        path.push(&entry.name);
        on_file(&entry.path());

        if entry.is_dir() {
            fs::create_dir_all(&path)?;
            return Ok(Walk::Continue);
        }
        let mut out = BufWriter::with_capacity(1 << 20, fs::File::create(&path)?);
        let mut remaining = entry.size as usize;
        let mut sector = xgd.base_sector + entry.sector;
        while remaining > 0 {
            if !container.read_sector(sector, &mut buf)? {
                return Err(Error::Format(format!("Unable to read sector {sector}.")));
            }
            let n = remaining.min(SECTOR_SIZE);
            out.write_all(&buf[..n])?;
            remaining -= n;
            sector += 1;
        }
        out.flush()?;
        Ok(Walk::Continue)
    })
}

/// One row of the sector information listing.
#[derive(Debug, Clone)]
pub struct FileInfo {
    pub is_file: bool,
    /// For files: the parent path; for directories: the directory's own path.
    pub path: String,
    pub filename: String,
    pub size: u32,
    /// Absolute first sector, or -1 for empty files.
    pub start_sector: i64,
    pub end_sector: i64,
}

/// Lists files and directories with their absolute sector ranges.
pub fn file_info(container: &mut Container, mut info: impl FnMut(FileInfo)) -> Result<()> {
    let base = container.xgd().base_sector as i64;
    walk(container, true, |_, entry| {
        let start = base + entry.sector as i64;
        let end = start + entry.sector_count() as i64 - 1;
        if entry.is_dir() {
            if entry.size > 0 {
                info(FileInfo {
                    is_file: false,
                    path: entry.path(),
                    filename: entry.name.clone(),
                    size: entry.size,
                    start_sector: start,
                    end_sector: end,
                });
            }
        } else {
            let empty = entry.size == 0;
            info(FileInfo {
                is_file: true,
                path: entry.parent.clone(),
                filename: entry.name.clone(),
                size: entry.size,
                start_sector: if empty { -1 } else { start },
                end_sector: if empty { -1 } else { end },
            });
        }
        Ok(Walk::Continue)
    })
}
