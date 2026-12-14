//! Reading the ISO out of .zip / .7z / .rar archives.

use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::utility::extension_lower;

/// An `.iso` file inside an archive.
#[derive(Debug, Clone)]
pub struct IsoEntry {
    pub name: String,
    pub size: u64,
    pub crc: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Zip,
    SevenZip,
    Rar,
}

fn kind(path: &Path) -> io::Result<Kind> {
    match extension_lower(path).as_str() {
        ".zip" => Ok(Kind::Zip),
        ".7z" => Ok(Kind::SevenZip),
        ".rar" => Ok(Kind::Rar),
        other => Err(io::Error::other(format!("Unsupported archive type '{other}'."))),
    }
}

fn is_iso(name: &str) -> bool {
    name.to_lowercase().ends_with(".iso")
}

/// Lists the `.iso` entries of an archive.
pub fn list_iso_entries(path: &Path) -> io::Result<Vec<IsoEntry>> {
    let mut result = Vec::new();
    match kind(path)? {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(io::Error::other)?;
            for i in 0..zip.len() {
                let file = zip.by_index_raw(i).map_err(io::Error::other)?;
                let name = file.name().map_err(io::Error::other)?.to_string();
                if !file.is_dir() && is_iso(&name) {
                    result.push(IsoEntry { name, size: file.size(), crc: Some(file.crc32()) });
                }
            }
        }
        Kind::SevenZip => {
            let archive = sevenz_rust2::Archive::open(path).map_err(io::Error::other)?;
            for entry in &archive.files {
                if entry.has_stream && !entry.is_directory() && is_iso(entry.name()) {
                    result.push(IsoEntry {
                        name: entry.name().to_string(),
                        size: entry.size(),
                        crc: entry.has_crc.then_some(entry.crc as u32),
                    });
                }
            }
        }
        Kind::Rar => {
            let listing = unrar::Archive::new(path).open_for_listing().map_err(io::Error::other)?;
            for header in listing {
                let header = header.map_err(io::Error::other)?;
                let name = header.filename.to_string_lossy().into_owned();
                if header.is_file() && is_iso(&name) {
                    result.push(IsoEntry { name, size: header.unpacked_size, crc: Some(header.file_crc) });
                }
            }
        }
    }
    Ok(result)
}

/// Streams one entry of an archive into `out`.
/// RAR entries are extracted to `scratch` first, since UnRAR can only write to files.
pub fn extract_entry(path: &Path, entry: &str, scratch: &Path, out: &mut dyn Write) -> io::Result<()> {
    match kind(path)? {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(io::Error::other)?;
            let mut file = zip.by_name(entry).map_err(io::Error::other)?;
            copy(&mut file, out)
        }
        Kind::SevenZip => {
            let mut reader =
                sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty()).map_err(io::Error::other)?;
            let mut result = Err(io::Error::other(format!("'{entry}' not found in archive.")));
            reader
                .for_each_entries(|e, data| {
                    if e.name() != entry {
                        return Ok(true);
                    }
                    result = copy(data, out);
                    Ok(false)
                })
                .map_err(io::Error::other)?;
            result
        }
        Kind::Rar => {
            std::fs::create_dir_all(scratch)?;
            let target = scratch.join("Repackinator.rar.temp");
            let mut archive = unrar::Archive::new(path).open_for_processing().map_err(io::Error::other)?;
            let mut found = false;
            while let Some(header) = archive.read_header().map_err(io::Error::other)? {
                archive = if !found && header.entry().filename.to_string_lossy() == entry {
                    found = true;
                    header.extract_to(&target).map_err(io::Error::other)?
                } else {
                    header.skip().map_err(io::Error::other)?
                };
            }
            if !found {
                return Err(io::Error::other(format!("'{entry}' not found in archive.")));
            }
            let result = copy(&mut BufReader::with_capacity(1 << 20, File::open(&target)?), out);
            let _ = std::fs::remove_file(&target);
            result
        }
    }
}

fn copy(reader: &mut dyn Read, out: &mut dyn Write) -> io::Result<()> {
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => return out.flush(),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        out.write_all(&buf[..n])?;
    }
}

/// Number of sectors in a redump Xbox ISO (with video partition) and its video partition.
pub const REDUMP_SECTORS: u64 = 0x3A_4D50;
pub const VIDEO_SECTORS: u64 = 0x3_0600;

/// Writes an ISO stream as two halves (`.1` / `.2`), dropping the video partition of
/// full redump images, like Repackinator's `ExtractSplitStream`.
pub struct ExtractSplitWriter<'a> {
    parts: [Box<dyn Write + 'a>; 2],
    processed: u64,
    iso_length: u64,
    skip: u64,
    split_at: u64,
    progress: &'a mut dyn FnMut(f32),
    cancel: &'a AtomicBool,
}

impl<'a> ExtractSplitWriter<'a> {
    pub fn new(
        part1: Box<dyn Write + 'a>,
        part2: Box<dyn Write + 'a>,
        iso_length: u64,
        progress: &'a mut dyn FnMut(f32),
        cancel: &'a AtomicBool,
    ) -> Self {
        let skip = if iso_length == REDUMP_SECTORS << 11 { VIDEO_SECTORS << 11 } else { 0 };
        let split_at = (iso_length - skip) / 4096 * 2048 + skip;
        Self { parts: [part1, part2], processed: 0, iso_length, skip, split_at, progress, cancel }
    }

    fn report(&mut self) {
        let fraction = if self.iso_length == 0 { 1.0 } else { self.processed as f32 / self.iso_length as f32 };
        (self.progress)(fraction);
    }
}

impl Write for ExtractSplitWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let mut data = buf;
        // Drop the video partition.
        if self.processed < self.skip {
            let drop = ((self.skip - self.processed) as usize).min(data.len());
            self.processed += drop as u64;
            data = &data[drop..];
        }
        // First half, up to the split point.
        if !data.is_empty() && self.processed < self.split_at {
            let n = ((self.split_at - self.processed) as usize).min(data.len());
            self.parts[0].write_all(&data[..n])?;
            self.processed += n as u64;
            data = &data[n..];
        }
        if !data.is_empty() {
            self.parts[1].write_all(data)?;
            self.processed += data.len() as u64;
        }
        self.report();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.parts[0].flush()?;
        self.parts[1].flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_writer_halves() {
        let cancel = AtomicBool::new(false);
        let mut progress = |_| {};
        let (mut a, mut b) = (Vec::new(), Vec::new());
        {
            let mut w = ExtractSplitWriter::new(Box::new(&mut a), Box::new(&mut b), 8192, &mut progress, &cancel);
            for chunk in vec![7u8; 8192].chunks(1000) {
                w.write_all(chunk).unwrap();
            }
        }
        assert_eq!((a.len(), b.len()), (4096, 4096));
    }
}
