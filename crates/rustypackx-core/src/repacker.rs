//! "Process": repackinates ISO / CCI images and ISO archives into attach folders.

use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use xboxkit::convert::{self, ProcessingOptions};
use xboxkit::{Container, ContainerKind, FATX_SAFE_SPLIT_POINT, Progress, xbe, xdvdfs};

use crate::archive::{self, ExtractSplitWriter};
use crate::attach::create_attach;
use crate::log::{LogLevel, Reporter};
use crate::utility::{extension_lower, file_name};
use crate::{CompressOption, Config, GameData, GroupingOption, ScrubOption, format_elapsed, gamedata};

const ACCEPTED: [&str; 6] = [".iso", ".cso", ".cci", ".zip", ".rar", ".7z"];
const TEMP_FOLDER: &str = "Repackinator-Temp";
pub const LOG_FILE: &str = "RepackLog.txt";

/// Where processed games are recorded.
pub enum SaveTarget {
    /// RepackList.json next to the executable.
    Default,
    /// Do not persist (callers handle it).
    None,
}

pub struct Repacker<'r, 'a> {
    reporter: &'r mut Reporter<'a>,
    cancel: &'r AtomicBool,
    section: Option<String>,
    save: SaveTarget,
}

/// Why a file was not turned into an output folder.
enum Skip {
    /// Already logged.
    Logged,
}

type Step<T> = Result<T, Skip>;

impl<'r, 'a> Repacker<'r, 'a> {
    /// `section` limits matching to one list of the database (`None` = every list).
    pub fn new(
        reporter: &'r mut Reporter<'a>,
        cancel: &'r AtomicBool,
        section: Option<&str>,
        save: SaveTarget,
    ) -> Self {
        let section = section.filter(|s| !crate::is_all_sections(s)).map(str::to_string);
        Self { reporter, cancel, section, save }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn fail<T>(&mut self, level: LogLevel, message: impl Into<String>) -> Step<T> {
        self.reporter.log(level, message);
        Err(Skip::Logged)
    }

    /// Processes every image / archive in the input folder.
    pub fn run(&mut self, games: &mut [GameData], config: &Config) {
        let start = Instant::now();
        if let Err(message) = validate_paths(config) {
            self.reporter.log(LogLevel::Error, message);
            return;
        }
        let section = self.section.clone();
        let missing_crcs =
            games.iter().filter(|g| g.in_section(section.as_deref()) && g.iso_checksum.is_empty()).count();
        if missing_crcs > 0 {
            self.reporter.log(
                LogLevel::Warning,
                format!("There are {missing_crcs} ISO CRC's missing this will cause compressed ISO's to take a while longer."),
            );
            self.reporter.blank();
        }
        self.reporter.progress = Default::default();
        self.reporter.send();

        let files = find_inputs(Path::new(&config.input_path), config.recurse_input);
        for (i, file) in files.iter().enumerate() {
            self.reporter
                .set_overall(i as f32 / files.len() as f32, format!("Processing {} of {}", i + 1, files.len()));
            if let Some(index) = self.process_file(file, games, config, missing_crcs == 0) {
                games[index].set_process(false);
                if matches!(self.save, SaveTarget::Default)
                    && let Err(e) = gamedata::save(games)
                {
                    self.reporter.log(LogLevel::Warning, format!("Unable to save RepackList.json: {e}"));
                }
            }
            if self.cancelled() {
                self.reporter.blank();
                self.reporter.log(LogLevel::Info, "Cancelled.");
                break;
            }
            self.reporter.blank();
        }
        self.reporter.progress.progress1 = 1.0;
        self.reporter.send();
        self.reporter.log(
            LogLevel::Done,
            format!("Completed Processing List (Time Taken {}).", format_elapsed(start.elapsed())),
        );
    }

    /// Returns the database index of a successfully processed game.
    fn process_file(&mut self, input: &Path, games: &[GameData], config: &Config, has_all_crcs: bool) -> Option<usize> {
        let name = file_name(input);
        if !input.is_file() {
            self.reporter.log(LogLevel::NotFound, format!("Not found as '{name}' does not exist."));
            return None;
        }
        self.reporter.log(LogLevel::Info, format!("Processing '{name}'..."));
        let start = Instant::now();
        let result = match extension_lower(input).as_str() {
            ".iso" | ".cso" | ".cci" => self.process_image(input, games, config),
            _ => self.process_archive(input, games, config, has_all_crcs),
        };
        let index = result.ok()?;
        self.reporter.log(
            LogLevel::Completed,
            format!("Completed Processing '{name}' (Time Taken {}).", format_elapsed(start.elapsed())),
        );
        Some(index)
    }

    /// Finds the database entry for a game's XBE and checks it is selected for processing.
    fn identify(&mut self, xbe_data: &[u8], games: &[GameData], input: &Path) -> Step<usize> {
        let Ok(cert) = xbe::read_certificate(xbe_data) else {
            return self.fail(LogLevel::Error, "Unable to get data from default.xbe.");
        };
        let (title_id, region, version) =
            (format!("{:08X}", cert.title_id), cert.region_string(), format!("{:08X}", cert.version));
        let section = self.section.as_deref();
        let name = file_name(input);
        match games.iter().position(|g| g.in_section(section) && g.matches(&title_id, &region, &version)) {
            Some(i) if games[i].is_process() => Ok(i),
            Some(_) => self.fail(
                LogLevel::Skipped,
                format!("Skipping '{name}' as requested to skip in dataset based on xbe info."),
            ),
            None => self.fail(
                LogLevel::NotFound,
                format!("Not found info for '{name}' as titleid, region and version not found in dataset."),
            ),
        }
    }

    /// Resolves (and recreates) the output folder for a game.
    fn prepare_output(&mut self, game: &GameData, config: &Config) -> Step<OutputNames> {
        for (field, value) in [
            ("Region", &game.region),
            ("XBE title", &game.xbe_title),
            ("Folder name", &game.folder_name),
            ("ISO name", &game.iso_name),
            ("Letter", &game.letter),
        ] {
            if value.is_empty() {
                return self.fail(LogLevel::Error, format!("{field} is empty in dataset."));
            }
        }
        if [&game.folder_name, &game.iso_name, &game.region, &game.letter]
            .iter()
            .any(|v| v.contains(['/', '\\']) || v.as_str() == "." || v.as_str() == "..")
        {
            return self.fail(LogLevel::Error, "Dataset names must not contain path separators.");
        }
        let mut output = PathBuf::from(&config.output_path);
        match config.grouping_option {
            GroupingOption::None => {}
            GroupingOption::Region => output.push(&game.region),
            GroupingOption::Letter => output.push(&game.letter),
            GroupingOption::RegionLetter => output.extend([&game.region, &game.letter]),
            GroupingOption::LetterRegion => output.extend([&game.letter, &game.region]),
        }
        let case = |s: &str| if config.uppercase { s.to_uppercase() } else { s.to_string() };
        let folder = output.join(case(&game.folder_name));
        if folder.exists() && fs::remove_dir_all(&folder).is_err() {
            return self.fail(
                LogLevel::Error,
                format!("Failed to delete directory '{}, close any windows accessing the folder.", folder.display()),
            );
        }
        if let Err(e) = fs::create_dir_all(&folder) {
            return self.fail(LogLevel::Error, format!("Unable to create '{}': {e}", folder.display()));
        }
        Ok(OutputNames { folder, iso_name: case(&game.iso_name), xbe_title: case(&game.xbe_title) })
    }

    /// Writes default.xbe, default.tbn and trainer.etm.
    fn write_attach(&mut self, xbe_data: &[u8], names: &OutputNames, config: &Config) -> Step<()> {
        let Some(attach) = create_attach(xbe_data, &names.xbe_title, &config.trainer_path, self.reporter) else {
            return Err(Skip::Logged);
        };
        let write = |name: &str, data: &[u8]| fs::write(names.folder.join(name), data);
        let result = (|| {
            if let Some(trainer) = &attach.trainer {
                write("trainer.etm", trainer)?;
            }
            if let Some(thumbnail) = &attach.thumbnail {
                write("default.tbn", thumbnail)?;
            }
            write("default.xbe", &attach.default_xbe)
        })();
        match result {
            Ok(()) => Ok(()),
            Err(e) => self.fail(LogLevel::Error, format!("Unable to write attach files: {e}")),
        }
    }

    /// Converts a mounted image into the output folder.
    fn write_image(&mut self, container: &mut Container, names: &OutputNames, config: &Config) -> Step<()> {
        let options = ProcessingOptions {
            remove_video_partition: false,
            scrub: config.scrub_option != ScrubOption::None,
            trim: config.scrub_option == ScrubOption::TrimScrub,
        };
        let (message, compress) = match config.compress_option {
            CompressOption::Cci => ("Creating Compressed ISO...", true),
            CompressOption::None => ("Creating ISO...", false),
        };
        self.reporter.log(LogLevel::Info, message);
        let reporter = &mut *self.reporter;
        let mut report = |p: f32| reporter.set_current(p, message);
        let mut progress = Progress::new(Some(&mut report), Some(self.cancel));
        // Both ISO and CCI output are split to stay under the FATX 4 GiB file size limit.
        let split = if config.no_split { 0 } else { FATX_SAFE_SPLIT_POINT };
        let result = if compress {
            convert::convert_to_cci(
                container,
                options,
                &names.folder.join(format!("{}.cci", names.iso_name)),
                split,
                &mut progress,
            )
        } else {
            convert::convert_to_iso(
                container,
                options,
                &names.folder.join(format!("{}.iso", names.iso_name)),
                split,
                &mut progress,
            )
        };
        match result {
            Ok(()) => {
                self.reporter.set_current(1.0, message);
                Ok(())
            }
            Err(xboxkit::Error::Cancelled) => Err(Skip::Logged),
            Err(e) => self.fail(LogLevel::Error, format!("Unable to process file: {e}")),
        }
    }

    fn process_image(&mut self, input: &Path, games: &[GameData], config: &Config) -> Step<usize> {
        let mut container = match ContainerKind::detect(input).map(|k| Container::open_as(input, k)) {
            None => return self.fail(LogLevel::Error, "Unable to detect container type."),
            Some(Err(e)) => return self.fail(LogLevel::Error, format!("Unable to mount container ({e}).")),
            Some(Ok(c)) => c,
        };
        let Ok((xbe_data, _)) = xdvdfs::read_default(&mut container) else {
            return self.fail(LogLevel::Error, "Unable to extract default.xbe.");
        };
        let index = self.identify(&xbe_data, games, input)?;
        let names = self.prepare_output(&games[index], config)?;

        let result = self
            .write_attach(&xbe_data, &names, config)
            .and_then(|_| self.write_image(&mut container, &names, config))
            .and_then(|_| if self.cancelled() { Err(Skip::Logged) } else { Ok(()) });
        if result.is_err() {
            let _ = fs::remove_dir_all(&names.folder);
        }
        result.map(|_| index)
    }

    fn process_archive(
        &mut self,
        input: &Path,
        games: &[GameData],
        config: &Config,
        has_all_crcs: bool,
    ) -> Step<usize> {
        let unpack_root = if config.unpack_path.is_empty() { &config.output_path } else { &config.unpack_path };
        let unpack = Path::new(unpack_root).join(TEMP_FOLDER);
        if unpack.exists() && fs::remove_dir_all(&unpack).is_err() {
            return self.fail(
                LogLevel::Error,
                format!("Failed to delete directory '{}, close any windows accessing the folder.", unpack.display()),
            );
        }
        if let Err(e) = fs::create_dir_all(&unpack) {
            return self.fail(LogLevel::Error, format!("Unable to create '{}': {e}", unpack.display()));
        }
        let result = self.process_archive_in(input, games, config, has_all_crcs, &unpack);
        let _ = fs::remove_dir_all(&unpack);
        result
    }

    fn process_archive_in(
        &mut self,
        input: &Path,
        games: &[GameData],
        config: &Config,
        has_all_crcs: bool,
        unpack: &Path,
    ) -> Step<usize> {
        let name = file_name(input);
        let entries = match archive::list_iso_entries(input) {
            Ok(e) => e,
            Err(e) => return self.fail(LogLevel::Error, format!("Failed to extract archive - {e}")),
        };
        let Some(entry) = entries.first() else {
            return self.fail(LogLevel::Error, "Repackinator only accepts archive containing an ISO file.");
        };
        if entries.len() > 1 {
            self.reporter.log(
                LogLevel::Warning,
                format!("Archive contains {} ISO files, only '{}' will be processed.", entries.len(), entry.name),
            );
        }

        // Quick check against the database by ISO CRC before spending time extracting.
        let crc = entry.crc.map(|c| format!("{c:08X}"));
        let known = crc.as_ref().and_then(|crc| {
            games.iter().find(|g| {
                g.in_section(self.section.as_deref())
                    && !g.iso_checksum.is_empty()
                    && format!("{:0>8}", g.iso_checksum).eq_ignore_ascii_case(crc)
            })
        });
        let wanted = known.map(GameData::is_process).unwrap_or(!has_all_crcs);
        if !wanted {
            return match known {
                Some(_) => self.fail(
                    LogLevel::Skipped,
                    format!("Skipping '{name}' as requested to skip in dataset based on user selection."),
                ),
                None => {
                    self.fail(LogLevel::NotFound, format!("Not found info for '{name}' as CRC not found in dataset."))
                }
            };
        }

        self.reporter.log(LogLevel::Info, "Extracting ISO...");
        let needs_second_pass = known.is_none()
            || config.compress_option != CompressOption::None
            || config.scrub_option != ScrubOption::None;
        let part1 = unpack.join("Repackinator.1.temp");
        let part2 = unpack.join("Repackinator.2.temp");
        let extracted = (|| -> std::io::Result<()> {
            let open = |p: &Path| -> std::io::Result<Box<dyn std::io::Write>> {
                Ok(Box::new(BufWriter::with_capacity(8 << 20, fs::File::create(p)?)))
            };
            let reporter = &mut *self.reporter;
            let mut progress = |p: f32| reporter.set_current(p, "Extracting ISO...");
            let mut writer =
                ExtractSplitWriter::new(open(&part1)?, open(&part2)?, entry.size, &mut progress, self.cancel);
            archive::extract_entry(input, &entry.name, unpack, &mut writer)
        })();
        if self.cancelled() {
            return Err(Skip::Logged);
        }
        if let Err(e) = extracted {
            return self.fail(LogLevel::Error, format!("Failed to extract archive - {e}"));
        }

        let mut container = match Container::open_as(&part1, ContainerKind::Iso) {
            Ok(c) => c,
            Err(e) => return self.fail(LogLevel::Error, format!("Unable to mount container ({e}).")),
        };
        let Ok((xbe_data, _)) = xdvdfs::read_default(&mut container) else {
            return self.fail(LogLevel::Error, "Unable to extract default.xbe.");
        };
        let index = self.identify(&xbe_data, games, input)?;
        let names = self.prepare_output(&games[index], config)?;

        let result = (if needs_second_pass {
            self.write_image(&mut container, &names, config)
        } else {
            drop(container);
            let moved = move_file(&part1, &names.folder.join(format!("{}.1.iso", names.iso_name)))
                .and_then(|_| move_file(&part2, &names.folder.join(format!("{}.2.iso", names.iso_name))));
            match moved {
                Ok(()) => Ok(()),
                Err(e) => self.fail(LogLevel::Error, format!("Unable to move ISO into output: {e}")),
            }
        })
        .and_then(|_| self.write_attach(&xbe_data, &names, config))
        .and_then(|_| if self.cancelled() { Err(Skip::Logged) } else { Ok(()) });
        if result.is_err() {
            let _ = fs::remove_dir_all(&names.folder);
        }
        result.map(|_| index)
    }
}

struct OutputNames {
    folder: PathBuf,
    iso_name: String,
    xbe_title: String,
}

/// Rename, falling back to copy + delete across drives.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    fs::copy(from, to)?;
    fs::remove_file(from)
}

fn same_path(a: &str, b: &str) -> bool {
    !a.is_empty()
        && !b.is_empty()
        && a.trim_end_matches(['/', '\\']).eq_ignore_ascii_case(b.trim_end_matches(['/', '\\']))
}

fn validate_paths(config: &Config) -> Result<(), &'static str> {
    if config.input_path.is_empty() || !Path::new(&config.input_path).is_dir() {
        return Err("Input path is invalid.");
    }
    if config.output_path.is_empty() || !Path::new(&config.output_path).is_dir() {
        return Err("Output path is invalid.");
    }
    if !config.unpack_path.is_empty() && !Path::new(&config.unpack_path).is_dir() {
        return Err("Unpack path is invalid.");
    }
    if same_path(&config.input_path, &config.output_path)
        || same_path(&config.input_path, &config.unpack_path)
        || same_path(&config.output_path, &config.unpack_path)
    {
        return Err("Input, Output & Unpack paths must be different.");
    }
    Ok(())
}

/// Lists input files breadth-first, skipping the second slice of split images.
pub fn find_inputs(input: &Path, recurse: bool) -> Vec<PathBuf> {
    let mut result = Vec::new();
    let mut queue = std::collections::VecDeque::from([input.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if recurse {
                    queue.push_back(path);
                }
                continue;
            }
            if !ACCEPTED.contains(&extension_lower(&path).as_str()) {
                continue;
            }
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            if stem.ends_with(".2") {
                continue;
            }
            result.push(path);
        }
    }
    result
}
