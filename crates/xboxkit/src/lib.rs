//! Original Xbox disc image toolkit.
//!
//! A Rust port of the parts of Team Resurgent's XboxToolkit that Repackinator uses:
//! XDVDFS (XISO) reading, the CCI (LZ4 compressed ISO) container, conversion between
//! them with scrubbing/trimming/splitting, building an XISO from a folder, and the
//! XBE certificate / title image and XPR texture helpers.

pub mod builder;
pub mod container;
pub mod convert;
mod lz4;
pub mod slices;
pub mod xbe;
pub mod xdvdfs;
pub mod xpr;

use std::sync::atomic::{AtomicBool, Ordering};

pub use container::{Container, ContainerKind, XgdInfo};
pub use slices::slices_from_file;

/// Size of one XGD sector.
pub const SECTOR_SIZE: usize = 0x800;
/// Sector of the XDVDFS volume descriptor relative to the data partition.
pub const XGD_ISO_BASE_SECTOR: u32 = 0x20;
pub const XGD_IMAGE_MAGIC: &[u8; 20] = b"MICROSOFT*XBOX*MEDIA";
pub const XGD_MAGIC_SECTOR_XDKI: u32 = XGD_ISO_BASE_SECTOR;
pub const XGD_MAGIC_SECTOR_XGD1: u32 = 0x30620;
pub const XGD_MAGIC_SECTOR_XGD2: u32 = 0x1FB40;
pub const XGD_MAGIC_SECTOR_XGD3: u32 = 0x4120;
/// Root directory sector used by extract-xiso style images.
pub const XISO_ROOT_DIRECTORY_SECTOR: u32 = 0x108;
pub const XISO_PAD_BYTE: u8 = 0xFF;
pub const XISO_FILE_MODULUS: u64 = 0x10000;

/// Largest slice Repackinator writes so files stay under the FATX 4 GiB limit
/// (and below what XBMC-based FTP servers truncate).
pub const FATX_SAFE_SPLIT_POINT: u64 = 0xFF00_0000;

pub type Sector = [u8; SECTOR_SIZE];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Format(String),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn format_err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Format(msg.into()))
}

/// Progress reporting and cancellation shared by the long-running operations.
pub struct Progress<'a> {
    report: Option<&'a mut dyn FnMut(f32)>,
    cancel: Option<&'a AtomicBool>,
    last: f32,
}

impl<'a> Progress<'a> {
    pub fn new(report: Option<&'a mut dyn FnMut(f32)>, cancel: Option<&'a AtomicBool>) -> Self {
        Self { report, cancel, last: -1.0 }
    }

    pub fn none() -> Progress<'static> {
        Progress { report: None, cancel: None, last: -1.0 }
    }

    /// Reports progress (0..=1), throttled to changes of 0.01%.
    pub fn report(&mut self, value: f32) {
        let rounded = (value * 10000.0).round() / 10000.0;
        if (rounded - self.last).abs() < 0.00005 {
            return;
        }
        self.last = rounded;
        if let Some(report) = self.report.as_mut() {
            report(rounded);
        }
    }

    pub fn check_cancel(&self) -> Result<()> {
        match self.cancel {
            Some(c) if c.load(Ordering::Relaxed) => Err(Error::Cancelled),
            _ => Ok(()),
        }
    }
}

pub(crate) fn round_up(value: u64, multiple: u64) -> u64 {
    value.div_ceil(multiple) * multiple
}

/// .NET `Encoding.ASCII.GetString`: bytes above 0x7F become '?'.
pub(crate) fn ascii_lossy(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| if b < 0x80 { b as char } else { '?' }).collect()
}

/// .NET `Encoding.ASCII.GetBytes`: characters above 0x7F become '?'.
pub(crate) fn ascii_bytes(s: &str) -> Vec<u8> {
    s.chars().map(|c| if (c as u32) < 0x80 { c as u8 } else { b'?' }).collect()
}

/// .NET `StringComparison.OrdinalIgnoreCase` ordering.
pub fn cmp_ordinal_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    let upper = |c: char| c.to_uppercase().next().unwrap_or(c);
    a.chars().map(upper).cmp(b.chars().map(upper))
}

/// Reads a NUL terminated UTF-8 string.
pub fn utf8_z(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Reads a NUL terminated UTF-16LE string.
pub fn utf16_z(bytes: &[u8]) -> String {
    let units: Vec<u16> =
        bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&u| u != 0).collect();
    String::from_utf16_lossy(&units)
}

pub(crate) fn le_u16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

pub(crate) fn le_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}
