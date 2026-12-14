//! Building the Cerbios attach `default.xbe` and the "Attach Update" action.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use xboxkit::xbe::{self, ImageType};

use crate::log::{LogLevel, Reporter};
use crate::{Config, GameData, format_elapsed, resources, utility};

/// Files that make up an attach folder.
pub struct Attach {
    pub default_xbe: Vec<u8>,
    /// Title image converted from the game's XBE, for `default.tbn`.
    pub thumbnail: Option<Vec<u8>>,
    /// Matching trainer, saved as `trainer.etm`.
    pub trainer: Option<Vec<u8>>,
}

/// Builds the attach XBE for a game from its `default.xbe` (or an existing attach).
/// Problems are logged; `None` means the attach could not be created.
pub fn create_attach(game_xbe: &[u8], title: &str, trainer_path: &str, reporter: &mut Reporter) -> Option<Attach> {
    let title_id = match xbe::read_certificate(game_xbe) {
        Ok(cert) => cert.title_id,
        Err(_) => {
            reporter.log(LogLevel::Error, "Unable to get data from default.xbe.");
            return None;
        }
    };
    let trainer = utility::find_matching_etm(trainer_path, title_id);
    let mut attach = if trainer.is_some() { resources::HERMES_MENU_XBE } else { resources::HERMES_XBE }.to_vec();

    let mut thumbnail = None;
    match xbe::read_image(game_xbe, ImageType::Title) {
        Some(xpr) => match xboxkit::xpr::convert_to_image(&xpr) {
            Some(image) => {
                if xbe::replace_attach_title_image(&mut attach, &xpr, &image).is_err() {
                    reporter.log(
                        LogLevel::Warning,
                        "Attach has no compatible title image slot, keeping its default image.",
                    );
                }
                thumbnail = Some(image);
            }
            None => {
                reporter.log(LogLevel::Error, "Failed to create jpg.");
                return None;
            }
        },
        None => reporter.log(LogLevel::Warning, "Failed to extract xpr as probably missing, will use default image."),
    }

    match xbe::replace_cert_info(&attach, game_xbe, title) {
        Ok(default_xbe) => Some(Attach { default_xbe, thumbnail, trainer }),
        Err(_) => {
            reporter.log(LogLevel::Error, "failed creating attach xbe.");
            None
        }
    }
}

pub(crate) enum FolderEvent<'p> {
    /// A folder to process, with the number scanned so far and known in total.
    Folder(&'p Path, usize, usize),
    Error(String),
}

/// Breadth-first walk of `root` and every folder below it. Return `false` to stop.
pub(crate) fn walk_folders(root: &Path, mut each: impl FnMut(FolderEvent) -> bool) {
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    let (mut scanned, mut total) = (0usize, 1usize);
    while let Some(folder) = queue.pop_front() {
        if !each(FolderEvent::Folder(&folder, scanned, total)) {
            break;
        }
        match std::fs::read_dir(&folder) {
            Ok(entries) => {
                let mut dirs: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
                dirs.sort();
                total += dirs.len();
                queue.extend(dirs);
            }
            Err(e) => {
                each(FolderEvent::Error(format!(
                    "Unable to get folders in '{}' as caused error '{e}'.",
                    folder.display()
                )));
            }
        }
        scanned += 1;
    }
}

fn update_folder(folder: &Path, config: &Config, games: &[GameData], reporter: &mut Reporter) {
    let path = folder.join("default.xbe");
    if !path.is_file() {
        return;
    }
    reporter.set_current(0.0, folder.display().to_string());
    let result = (|| -> Result<(), String> {
        let data = std::fs::read(&path).map_err(|e| e.to_string())?;
        let Ok(cert) = xbe::read_certificate(&data) else {
            reporter.log(LogLevel::Error, "Unable to get data from default.xbe.");
            return Ok(());
        };
        let (title_id, region, version) =
            (format!("{:08X}", cert.title_id), cert.region_string(), format!("{:08X}", cert.version));
        let mut title = cert.title();
        if let Some(game) = games.iter().rev().find(|g| g.matches(&title_id, &region, &version)) {
            title = game.xbe_title.clone();
        }
        if config.uppercase {
            title = title.to_uppercase();
        }
        let Some(attach) = create_attach(&data, &title, &config.trainer_path, reporter) else { return Ok(()) };
        if let Some(trainer) = &attach.trainer {
            std::fs::write(folder.join("trainer.etm"), trainer).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, &attach.default_xbe).map_err(|e| e.to_string())?;
        reporter.log(LogLevel::Completed, format!("Updated '{}'.", path.display()));
        reporter.set_current(1.0, folder.display().to_string());
        Ok(())
    })();
    if let Err(e) = result {
        reporter.log(LogLevel::Error, format!("Attach Updating '{}' caused error '{e}'.", path.display()));
    }
}

/// Rewrites every attach `default.xbe` under the output folder with the current attach.
pub fn update_attaches(games: &[GameData], config: &Config, reporter: &mut Reporter, cancel: &AtomicBool) -> bool {
    let start = Instant::now();
    let output = Path::new(&config.output_path);
    if config.output_path.is_empty() || !output.is_dir() {
        reporter.log(LogLevel::Error, "Output path is invalid.");
        return false;
    }
    reporter.progress = Default::default();
    reporter.set_overall(0.0, "Searching Directories");
    walk_folders(output, |event| match event {
        FolderEvent::Folder(folder, scanned, total) => {
            reporter.set_overall(scanned as f32 / total as f32, "Searching Directories");
            update_folder(folder, config, games, reporter);
            !cancel.load(Ordering::Relaxed)
        }
        FolderEvent::Error(message) => {
            reporter.log(LogLevel::Error, message);
            true
        }
    });
    reporter.set_overall(1.0, "Searching Directories");
    reporter
        .log(LogLevel::Done, format!("Completed Attach Updating (Time Taken {}).", format_elapsed(start.elapsed())));
    true
}
