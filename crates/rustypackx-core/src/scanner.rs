//! "Scan Output": marks games already present in the output folder as not to be processed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use xboxkit::{Container, ContainerKind, xbe, xdvdfs};

use crate::attach::{FolderEvent, walk_folders};
use crate::log::{LogLevel, Reporter};
use crate::{Config, GameData, format_elapsed};

fn files_with_extension(folder: &Path, ext: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)))
        .collect();
    files.sort();
    files
}

fn scan_folder(folder: &Path, games: &mut [GameData], section: Option<&str>, reporter: &mut Reporter) {
    let isos = files_with_extension(folder, "iso");
    let ccis = files_with_extension(folder, "cci");
    let csos = files_with_extension(folder, "cso");
    let kinds = [!isos.is_empty(), !ccis.is_empty(), !csos.is_empty()].iter().filter(|&&b| b).count();
    if kinds == 0 {
        return;
    }
    reporter.set_current(0.0, folder.display().to_string());
    if kinds > 1 {
        reporter.log(LogLevel::Error, format!("Folder '{}' contains mixed ISO and CCI.", folder.display()));
        return;
    }
    let (file, kind) = if let Some(f) = isos.first() {
        (f, ContainerKind::Iso)
    } else if let Some(f) = ccis.first() {
        (f, ContainerKind::Cci)
    } else {
        reporter.log(LogLevel::Error, "CSO files are not supported.");
        return;
    };

    let xbe_data = match Container::open_as(file, kind) {
        Ok(mut container) => match xdvdfs::read_default(&mut container) {
            Ok((data, _)) => data,
            Err(_) => {
                reporter.log(LogLevel::Error, "Unable to extract default.xbe.");
                return;
            }
        },
        Err(_) => {
            reporter.log(LogLevel::Error, "Unable to mount container.");
            return;
        }
    };
    let Ok(cert) = xbe::read_certificate(&xbe_data) else {
        reporter.log(LogLevel::Error, "Unable to get data from default.xbe.");
        return;
    };
    let (title_id, region, version) =
        (format!("{:08X}", cert.title_id), cert.region_string(), format!("{:08X}", cert.version));
    match games.iter_mut().find(|g| g.in_section(section) && g.matches(&title_id, &region, &version)) {
        Some(game) => {
            game.set_process(false);
            reporter.log(LogLevel::Completed, format!("Game found '{}'.", game.xbe_title));
        }
        None => reporter.log(
            LogLevel::Warning,
            format!("Game not found with TitleID = {title_id}, Region = '{region}', Version = {version}."),
        ),
    }
    reporter.set_current(1.0, folder.display().to_string());
}

/// Scans the output folder; every game found gets `Process = "N"` in `games`.
pub fn scan_output(
    games: &mut [GameData],
    section: Option<&str>,
    config: &Config,
    reporter: &mut Reporter,
    cancel: &AtomicBool,
) -> bool {
    let start = Instant::now();
    let output = Path::new(&config.output_path);
    if config.output_path.is_empty() || !output.is_dir() {
        reporter.log(LogLevel::Error, "Output path is invalid.");
        return false;
    }
    reporter.progress = Default::default();
    reporter.set_overall(0.0, "Scanning Directories");
    walk_folders(output, |event| match event {
        FolderEvent::Folder(folder, scanned, total) => {
            reporter.set_overall(scanned as f32 / total as f32, "Scanning Directories");
            scan_folder(folder, games, section, reporter);
            !cancel.load(Ordering::Relaxed)
        }
        FolderEvent::Error(message) => {
            reporter.log(LogLevel::Error, message);
            true
        }
    });
    reporter.set_overall(1.0, "Scanning Directories");
    reporter.log(LogLevel::Done, format!("Completed Scanning List (Time Taken {}).", format_elapsed(start.elapsed())));
    true
}
