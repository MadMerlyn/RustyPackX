//! Pre-flight check for "Process": what each input file will become, before anything is written.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use xboxkit::{Container, ContainerKind, xdvdfs};

use crate::repacker::{find_inputs, input_size, inside, match_crc, match_xbe, output_names, validate_paths};
use crate::utility::extension_lower;
use crate::{Config, GameData};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanStatus {
    /// Matched a game ticked for processing.
    Ready,
    /// Matched a game that is not ticked.
    Skipped,
    /// Not in the list (for the chosen section).
    NotInList,
    /// An archive whose CRC is not in the list: it is extracted and identified during the run.
    CheckedDuringRun,
    /// Cannot be processed as things stand.
    Problem(String),
}

#[derive(Debug, Clone)]
pub struct PlanItem {
    pub input: PathBuf,
    pub size: u64,
    pub status: PlanStatus,
    /// The matched database entry.
    pub game: Option<usize>,
    /// The output image path, for matched games.
    pub output: Option<PathBuf>,
    /// A caution that does not stop processing (replacing existing output, duplicates).
    pub note: Option<String>,
    /// Identity read from an image's default.xbe (not available for archives).
    pub xbe: Option<XbeIdentity>,
}

/// What a game's default.xbe says about it: enough to add it to the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XbeIdentity {
    pub title_id: String,
    pub region: String,
    pub version: String,
    pub title: String,
}

/// Identifies every input file. `progress(done, total)` is called as files are read.
/// `Err` when the configured paths are unusable.
pub fn plan(
    games: &[GameData],
    config: &Config,
    section: Option<&str>,
    progress: &mut dyn FnMut(usize, usize),
    cancel: &AtomicBool,
) -> Result<Vec<PlanItem>, String> {
    validate_paths(config, true).map_err(str::to_string)?;
    let files = find_inputs(Path::new(&config.input_path), config.recurse_input);
    plan_files(&files, games, config, section, progress, cancel)
}

/// Like [`plan`], for an explicit list of files (the Input folder setting is not needed).
pub fn plan_files(
    files: &[PathBuf],
    games: &[GameData],
    config: &Config,
    section: Option<&str>,
    progress: &mut dyn FnMut(usize, usize),
    cancel: &AtomicBool,
) -> Result<Vec<PlanItem>, String> {
    validate_paths(config, false).map_err(str::to_string)?;
    let section = section.filter(|s| !crate::is_all_sections(s));
    let has_all_crcs = !games.iter().any(|g| g.in_section(section) && g.iso_checksum.is_empty());
    let output_root = Path::new(&config.output_path);
    let mut items = Vec::with_capacity(files.len());
    for (i, input) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress(i, files.len());
        let size = input_size(input);
        let (status, game, xbe) = if inside(input, output_root) {
            (PlanStatus::Problem("The file is inside the Output folder.".into()), None, None)
        } else {
            identify(input, games, section, has_all_crcs)
        };
        let mut item = PlanItem { input: input.clone(), size, status, game, output: None, note: None, xbe };
        if let Some(index) = game {
            match output_names(&games[index], config) {
                Ok(names) => {
                    item.output = Some(names.image_path(config));
                    if names.folder.exists() {
                        item.note = Some("Replaces the existing output folder.".into());
                    }
                }
                Err(message) if item.status == PlanStatus::Ready => item.status = PlanStatus::Problem(message),
                Err(_) => {}
            }
        }
        items.push(item);
    }
    progress(files.len(), files.len());

    // Two inputs for the same game write to the same folder: the later one wins.
    let mut first: HashMap<usize, usize> = HashMap::new();
    for i in 0..items.len() {
        let Some(game) = items[i].game.filter(|_| items[i].status == PlanStatus::Ready) else { continue };
        match first.get(&game) {
            Some(&earlier) => {
                let name = crate::utility::file_name(&items[earlier].input);
                items[i].note = Some(format!("Same game as '{name}', and replaces its output."));
            }
            None => {
                first.insert(game, i);
            }
        }
    }
    Ok(items)
}

fn identify(
    input: &Path,
    games: &[GameData],
    section: Option<&str>,
    has_all_crcs: bool,
) -> (PlanStatus, Option<usize>, Option<XbeIdentity>) {
    let status_for = |index: usize| {
        if games[index].is_process() { PlanStatus::Ready } else { PlanStatus::Skipped }
    };
    let problem = |m: String| (PlanStatus::Problem(m), None, None);
    match extension_lower(input).as_str() {
        ".iso" | ".cso" | ".cci" => {
            let mut container = match ContainerKind::detect(input).map(|k| Container::open_as(input, k)) {
                None => return problem("Unsupported image type.".into()),
                Some(Err(e)) => return problem(format!("Unable to open image ({e}).")),
                Some(Ok(c)) => c,
            };
            let Ok((xbe, _)) = xdvdfs::read_default(&mut container) else {
                return problem("Unable to read default.xbe.".into());
            };
            let identity = xboxkit::xbe::read_certificate(&xbe).ok().map(|cert| XbeIdentity {
                title_id: format!("{:08X}", cert.title_id),
                region: cert.region_string(),
                version: format!("{:08X}", cert.version),
                title: cert.title(),
            });
            match match_xbe(&xbe, games, section) {
                Err(()) => problem("Unable to read the XBE certificate.".into()),
                Ok(None) => (PlanStatus::NotInList, None, identity),
                Ok(Some(i)) => (status_for(i), Some(i), identity),
            }
        }
        _ => {
            let entries = match crate::archive::list_iso_entries(input) {
                Ok(e) => e,
                Err(e) => return problem(format!("Unable to read archive ({e}).")),
            };
            let Some(entry) = entries.first() else {
                return problem("Archive contains no ISO file.".into());
            };
            match entry.crc.and_then(|crc| match_crc(games, section, crc)) {
                Some(i) => (status_for(i), Some(i), None),
                None if has_all_crcs => (PlanStatus::NotInList, None, None),
                None => (PlanStatus::CheckedDuringRun, None, None),
            }
        }
    }
}
