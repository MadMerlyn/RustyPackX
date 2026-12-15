//! RustyPackX engine: a Rust reimplementation of Repackinator.Core.

pub mod archive;
pub mod attach;
pub mod clashes;
pub mod config;
pub mod gamedata;
pub mod inspect;
mod json;
pub mod log;
pub mod preflight;
pub mod repacker;
pub mod resources;
pub mod scanner;
pub mod utility;

pub use config::{CompressOption, Config, GameDataFilter, GroupingOption, ScrubOption};
pub use gamedata::GameData;
pub use log::{LogLevel, LogMessage, ProgressInfo};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Section name meaning "every list" (the UI's label and the legacy config value).
pub const ALL_SECTIONS: &str = "All Sections";
pub const ALL_SECTIONS_LEGACY: &str = "[AllSections]";

pub fn is_all_sections(section: &str) -> bool {
    section.is_empty() || section.eq_ignore_ascii_case(ALL_SECTIONS) || section == ALL_SECTIONS_LEGACY
}

/// Formats a byte count as `512 KB`, `3.4 GB`...
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.1} {}", UNITS[unit]) }
}

/// Formats elapsed time as `HH:MM:SS`.
pub fn format_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs();
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

// UnRAR's power-management code calls advapi32 (OpenProcessToken...), which unrar_sys does not link.
#[cfg(windows)]
#[link(name = "advapi32")]
unsafe extern "system" {}
