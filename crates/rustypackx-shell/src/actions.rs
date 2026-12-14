//! The command line actions (ports of Repackinator.Shell's Console* classes).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use rustypackx_core::log::Reporter;
use rustypackx_core::repacker::{Repacker, SaveTarget};
use rustypackx_core::{CompressOption, Config, GroupingOption, LogMessage, ProgressInfo, ScrubOption, gamedata};
use xboxkit::convert::{self, ProcessingOptions};
use xboxkit::xdvdfs::{self, ContainerType};
use xboxkit::{Container, FATX_SAFE_SPLIT_POINT, Progress, builder, slices_from_file, xbe};

use crate::opts::{Opt, OptionError, Parsed, flag, value};

pub type ActionResult = Result<i32, OptionError>;

pub struct Action {
    pub name: &'static str,
    pub summary: &'static str,
    pub options: &'static [Opt],
    pub run: fn(&Parsed) -> ActionResult,
}

const HELP: Opt = flag(&["h", "help"], "show help");
const WAIT: Opt = flag(&["w", "wait"], "Wait on exit");
const QUIET: Opt = flag(&["q", "quiet"], "Suppress status output");

pub fn actions() -> Vec<Action> {
    let mut list = vec![
        Action {
            name: "Pack",
            summary: "Pack a folder into ISO or CCI format",
            options: const {
                &[
                    value(&["i", "input"], "Input folder"),
                    value(&["o", "output"], "Output file"),
                    flag(&["c", "compress"], "Compress (CCI)"),
                    flag(&["n", "nosplit"], "No Split of output file"),
                    value(&["l", "log"], "log file"),
                    HELP,
                    WAIT,
                    QUIET,
                ]
            },
            run: pack,
        },
        Action {
            name: "Repack",
            summary: "Repackinate a collection of Xbox disk images",
            options: const {
                &[
                    value(&["i", "input"], "Input folder"),
                    value(&["o", "output"], "Output folder"),
                    value(&["p", "unpack"], "Unpack folder for temporary extraction (optional)"),
                    value(&["g", "grouping"], "Grouping (None *default*, Region, Letter, RegionLetter, LetterRegion)"),
                    flag(&["u", "uppercase"], "Uppercase"),
                    flag(&["r", "recurse"], "Recurse (Traverse Subdirs)"),
                    flag(&["c", "compress"], "Compress (CCI)"),
                    flag(&["s", "scrub"], "Scrub"),
                    flag(&["t", "trimscrub"], "TrimScrub"),
                    flag(&["n", "nosplit"], "No Split of output file"),
                    value(&["e", "trainer"], "Trainer (.etm) folder (optional)"),
                    value(&["l", "log"], "log file"),
                    HELP,
                    WAIT,
                ]
            },
            run: repack,
        },
        Action {
            name: "Convert",
            summary: "Convert one Xbox disk image format to another",
            options: const {
                &[
                    value(&["i", "input"], "Input file"),
                    value(&["o", "output"], "Output file or directory (optional, defaults to 'Converted' subfolder)"),
                    flag(&["c", "compress"], "Compress (CCI)"),
                    flag(&["s", "scrub"], "Scrub"),
                    flag(&["t", "trim"], "TrimScrub"),
                    flag(&["n", "nosplit"], "No Split of output file"),
                    HELP,
                    WAIT,
                    QUIET,
                ]
            },
            run: convert_action,
        },
        Action {
            name: "Extract",
            summary: "Extract files from Xbox disk image",
            options: const {
                &[
                    value(&["i", "input"], "Input file"),
                    value(&["o", "output"], "Output directory (optional, defaults to folder with input name)"),
                    HELP,
                    WAIT,
                    QUIET,
                ]
            },
            run: extract,
        },
        Action {
            name: "Compare",
            summary: "Compare two Xbox disk images",
            options: const {
                &[
                    value(&["f", "first"], "First file to compare"),
                    value(&["s", "second"], "Second file to compare"),
                    flag(&["c", "compare"], "Perform comparison (requires both -f and -s)"),
                    HELP,
                    WAIT,
                ]
            },
            run: compare,
        },
        Action {
            name: "Info",
            summary: "Show Xbox disk data sector information",
            options: const {
                &[
                    value(&["i", "input"], "Input file"),
                    value(&["o", "output"], "Output file (optional, defaults to console)"),
                    HELP,
                    WAIT,
                    QUIET,
                ]
            },
            run: info,
        },
        Action {
            name: "Checksum",
            summary: "Calculate checksum of Xbox disk image sectors",
            options: const {
                &[
                    value(&["i", "input"], "Input file"),
                    value(&["o", "output"], "Output file (optional, defaults to console)"),
                    HELP,
                    WAIT,
                    QUIET,
                ]
            },
            run: checksum,
        },
        Action {
            name: "XbeInfo",
            summary: "Extract XBE certificate information from disk image",
            options: const {
                &[
                    value(&["i", "input"], "Input file (ISO or CCI)"),
                    value(&["o", "output"], "Output file (optional, defaults to console)"),
                    HELP,
                    WAIT,
                    QUIET,
                ]
            },
            run: xbe_info,
        },
    ];
    if cfg!(windows) {
        list.push(Action {
            name: "Register",
            summary: "Register context menu (Windows, requires admin)",
            options: &[HELP, WAIT],
            run: crate::context_menu::register_action,
        });
        list.push(Action {
            name: "Unregister",
            summary: "Unregister context menu (Windows, requires admin)",
            options: &[HELP, WAIT],
            run: crate::context_menu::unregister_action,
        });
    }
    list
}

/// Prints `Progress  42%` in place.
pub struct ProgressLine {
    previous: f32,
    quiet: bool,
    padded: bool,
}

impl ProgressLine {
    pub fn new(quiet: bool) -> Self {
        Self { previous: -1.0, quiet, padded: true }
    }

    fn unpadded(quiet: bool) -> Self {
        Self { previous: -1.0, quiet, padded: false }
    }

    pub fn update(&mut self, fraction: f32) {
        let amount = (fraction * 100.0).round();
        if self.quiet || amount == self.previous {
            return;
        }
        self.previous = amount;
        if self.padded {
            print!("\rProgress {amount:>3}%");
        } else {
            print!("\rProgress {amount}%");
        }
        let _ = std::io::stdout().flush();
    }
}

fn full_path(path: &str) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path))
}

fn print_slices(header: &str, input: &Path) {
    println!("{header}");
    for slice in slices_from_file(input) {
        println!("{}", slice.file_name().unwrap_or_default().to_string_lossy());
    }
}

fn open_container(input: &Path) -> Result<Container, String> {
    if xboxkit::ContainerKind::detect(input).is_none() {
        return Err("Unable to detect container type.".into());
    }
    Container::open(input).map_err(|e| format!("Unable to mount container ({e})."))
}

/// Opens a log file, creating its folder.
fn open_log(path: &str) -> Result<Option<fs::File>, OptionError> {
    if path.is_empty() {
        return Ok(None);
    }
    let path = full_path(path);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    fs::File::create(&path).map(Some).map_err(|_| OptionError::from("log is not a valid filepath."))
}

/// Writes either to a file (when `-o` was given) or to stdout.
fn output_writer(output: &str) -> Result<Box<dyn Write>, String> {
    if output.is_empty() {
        return Ok(Box::new(std::io::stdout()));
    }
    let path = full_path(output);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    fs::File::create(&path).map(|f| Box::new(std::io::BufWriter::new(f)) as Box<dyn Write>).map_err(|e| e.to_string())
}

fn with_extension(path: PathBuf, ext: &str) -> PathBuf {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) { path } else { path.with_extension(ext) }
}

fn report_error(quiet: bool, message: &str) -> i32 {
    if !quiet {
        println!("Error: {message}");
    }
    1
}

fn pack(o: &Parsed) -> ActionResult {
    let quiet = o.flag("q");
    if o.get("i").is_empty() {
        return Err("input not specified.".into());
    }
    let input = full_path(&o.get("i"));
    if !input.is_dir() {
        return Err("input directory does not exist.".into());
    }
    if o.get("o").is_empty() {
        return Err("output not specified.".into());
    }
    let compress = o.flag("c");
    let output = with_extension(full_path(&o.get("o")), if compress { "cci" } else { "iso" });
    if let Some(dir) = output.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let split = if o.flag("n") { 0 } else { FATX_SAFE_SPLIT_POINT };
    let mut log = open_log(&o.get("l"))?;

    if !quiet {
        println!(
            "Packing folder:\n{}\nTo:\n{}\nType: {}\n",
            input.display(),
            output.display(),
            if compress { "CCI" } else { "ISO" }
        );
    }
    let mut line = ProgressLine::new(quiet);
    let mut report = |p: f32| line.update(p);
    let mut progress = Progress::new(Some(&mut report), None);
    let result = if compress {
        builder::folder_to_cci(&input, &output, split, &mut progress)
    } else {
        builder::folder_to_iso(&input, &output, split, &mut progress)
    };
    let message = match &result {
        Ok(()) => "Pack completed successfully.".to_string(),
        Err(e) => format!("Pack failed: {e}"),
    };
    if let Some(log) = log.as_mut() {
        let _ = writeln!(log, "{message}");
    }
    if !quiet {
        println!("\n{message}");
    }
    Ok(if result.is_ok() { 0 } else { 1 })
}

fn repack(o: &Parsed) -> ActionResult {
    if o.get("i").is_empty() {
        return Err("input not specified.".into());
    }
    let input = full_path(&o.get("i"));
    if !input.is_dir() {
        return Err("input directory does not exist.".into());
    }
    if o.get("o").is_empty() {
        return Err("output not specified.".into());
    }
    let output = full_path(&o.get("o"));
    let grouping = match o.get("g").to_uppercase().as_str() {
        "" | "NONE" => GroupingOption::None,
        "REGION" => GroupingOption::Region,
        "LETTER" => GroupingOption::Letter,
        "REGIONLETTER" => GroupingOption::RegionLetter,
        "LETTERREGION" => GroupingOption::LetterRegion,
        _ => return Err("grouping is not valid.".into()),
    };
    let unpack = if o.get("p").is_empty() {
        String::new()
    } else {
        let unpack = full_path(&o.get("p"));
        fs::create_dir_all(&unpack).map_err(|_| OptionError::from("unpack is not a valid directory."))?;
        unpack.to_string_lossy().into_owned()
    };
    let _ = fs::create_dir_all(&output);
    let mut log_file = open_log(&o.get("l"))?;

    let config = Config {
        input_path: input.to_string_lossy().into_owned(),
        output_path: output.to_string_lossy().into_owned(),
        unpack_path: unpack,
        trainer_path: o.get("e"),
        grouping_option: grouping,
        recurse_input: o.flag("r"),
        uppercase: o.flag("u"),
        compress_option: if o.flag("c") { CompressOption::Cci } else { CompressOption::None },
        no_split: o.flag("n"),
        scrub_option: if o.flag("t") {
            ScrubOption::TrimScrub
        } else if o.flag("s") {
            ScrubOption::Scrub
        } else {
            ScrubOption::None
        },
        ..Config::default()
    };
    let mut games = match gamedata::load() {
        Ok(g) => g,
        Err(e) => {
            println!("Unable to load RepackList.json: {e}");
            return Ok(1);
        }
    };

    let mut on_log = |m: LogMessage| {
        println!("\r{} {} - {}", m.time_string(), m.level, m.message);
        if let Some(f) = log_file.as_mut() {
            let _ = f.write_all(m.to_log_format().as_bytes());
        }
    };
    let mut previous = (String::new(), -1.0f32, -1.0f32);
    let mut on_progress = |p: &ProgressInfo| {
        if !p.progress1_text.is_empty() && p.progress1_text != previous.0 {
            println!("{}", p.progress1_text);
            previous.0 = p.progress1_text.clone();
        }
        let amount = (p.progress2 * 100.0).round();
        if !p.progress2_text.is_empty() && amount != previous.2 {
            print!("\r{} - Progress {amount:>3}%", p.progress2_text);
            let _ = std::io::stdout().flush();
            previous.2 = amount;
        }
        previous.1 = (p.progress1 * 100.0).round();
    };
    let cancel = AtomicBool::new(false);
    let mut reporter =
        Reporter::new(&mut on_log, &mut on_progress, Some(PathBuf::from(rustypackx_core::repacker::LOG_FILE)));
    Repacker::new(&mut reporter, &cancel, None, SaveTarget::Default).run(&mut games, &config);
    println!("\nRepack completed.");
    Ok(0)
}

fn convert_action(o: &Parsed) -> ActionResult {
    let quiet = o.flag("q");
    if o.get("i").is_empty() {
        return Err("Input file not specified.".into());
    }
    let input = full_path(&o.get("i"));
    if !input.is_file() {
        return Err("Input file does not exist.".into());
    }
    let compress = o.flag("c");
    let ext = if compress { "cci" } else { "iso" };
    let base_name = xboxkit::slices::name_from_slice(&input);

    let output_file = if !o.get("o").is_empty() {
        let raw = o.get("o");
        let out = full_path(&raw);
        if out.is_dir() || raw.ends_with(['/', '\\']) {
            fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            out.join(format!("{base_name}.{ext}"))
        } else {
            if let Some(dir) = out.parent() {
                fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            with_extension(out, ext)
        }
    } else {
        let out = input.parent().ok_or("Unable to get directory from input.")?.join("Converted");
        fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        out.join(format!("{base_name}.{ext}"))
    };

    if !quiet {
        print_slices("Converting:", &input);
        println!("To: {}\n", output_file.display());
    }
    let mut container = match open_container(&input) {
        Ok(c) => c,
        Err(e) => return Ok(report_error(quiet, &e)),
    };
    let options =
        ProcessingOptions { remove_video_partition: false, scrub: o.flag("s") || o.flag("t"), trim: o.flag("t") };
    let mut line = ProgressLine::new(quiet);
    let mut report = |p: f32| line.update(p);
    let mut progress = Progress::new(Some(&mut report), None);
    let split = if o.flag("n") { 0 } else { FATX_SAFE_SPLIT_POINT };
    let result = if compress {
        convert::convert_to_cci(&mut container, options, &output_file, split, &mut progress)
    } else {
        convert::convert_to_iso(&mut container, options, &output_file, split, &mut progress)
    };
    if let Err(e) = result {
        return Ok(report_error(quiet, &format!("Unable to convert to {}: {e}", ext.to_uppercase())));
    }
    if !quiet {
        println!("\nConversion completed.");
    }
    Ok(0)
}

fn extract(o: &Parsed) -> ActionResult {
    let quiet = o.flag("q");
    if o.get("i").is_empty() {
        return Err("Input file not specified.".into());
    }
    let input = full_path(&o.get("i"));
    if !input.is_file() {
        return Err("Input file does not exist.".into());
    }
    let output = if o.get("o").is_empty() {
        input.parent().ok_or("Unable to get directory name from input.")?.join(xboxkit::slices::name_from_slice(&input))
    } else {
        full_path(&o.get("o"))
    };
    if !quiet {
        print_slices("Extracting From:", &input);
        println!("To: {}\nExtracting...", output.display());
    }
    let mut container = match open_container(&input) {
        Ok(c) => c,
        Err(e) => return Ok(report_error(quiet, &e)),
    };
    if let Err(e) = xdvdfs::extract_files(&mut container, &output, |name| {
        if !quiet {
            println!("  {name}");
        }
    }) {
        return Ok(report_error(quiet, &format!("Unable to extract files: {e}")));
    }
    if !quiet {
        println!("\nExtract completed.");
    }
    Ok(0)
}

fn compare(o: &Parsed) -> ActionResult {
    let (first_arg, second_arg, run) = (o.get("f"), o.get("s"), o.flag("c"));
    if first_arg.is_empty() && second_arg.is_empty() && !run {
        return Err(
            "No parameters specified. Use -f to set first file, -s to set second file, or -c to compare.".into()
        );
    }
    let mut config = Config::load();
    let mut first = config.compare_first.clone();
    let mut second = config.compare_second.clone();
    if !first_arg.is_empty() {
        if !Path::new(&first_arg).is_file() {
            return Err("First is not a valid file.".into());
        }
        first = full_path(&first_arg).to_string_lossy().into_owned();
        config.compare_first = first.clone();
        let _ = config.save();
    }
    if !second_arg.is_empty() {
        if !Path::new(&second_arg).is_file() {
            return Err("Second is not a valid file.".into());
        }
        second = full_path(&second_arg).to_string_lossy().into_owned();
        config.compare_second = second.clone();
        let _ = config.save();
    }
    if run && (first.is_empty() || second.is_empty()) {
        return Err(
            "Both first and second files must be specified (use -f to set first, or it will be loaded from config)."
                .into(),
        );
    }
    if first.is_empty() || second.is_empty() {
        if !first_arg.is_empty() {
            println!("First file set to '{first}'.");
        }
        return Ok(0);
    }
    let (first, second) = (PathBuf::from(first), PathBuf::from(second));
    if !first.is_file() {
        return Err("First file does not exist.".into());
    }
    if !second.is_file() {
        return Err("Second file does not exist.".into());
    }
    print_slices("Comparing:", &first);
    print_slices("Against:", &second);
    println!();
    let mut c1 = match open_container(&first) {
        Ok(c) => c,
        Err(e) => return Ok(report_error(false, &format!("{e} (first file)"))),
    };
    let mut c2 = match open_container(&second) {
        Ok(c) => c,
        Err(e) => return Ok(report_error(false, &format!("{e} (second file)"))),
    };
    let mut line = ProgressLine::unpadded(false);
    let mut report = |p: f32| line.update(p);
    let mut progress = Progress::new(Some(&mut report), None);
    convert::compare(&mut c1, &mut c2, &mut |s| println!("\r{s}"), &mut progress);
    println!("\nCompare completed.");
    Ok(0)
}

fn info(o: &Parsed) -> ActionResult {
    let quiet = o.flag("q");
    if o.get("i").is_empty() {
        return Err("Input file not specified.".into());
    }
    let input = full_path(&o.get("i"));
    if !input.is_file() {
        return Err("Input file does not exist.".into());
    }
    let mut out = output_writer(&o.get("o")).map_err(|e| e.to_string())?;
    if !quiet {
        print_slices("Getting Info From:", &input);
        println!();
    }
    let _ = writeln!(out, "Type,Filename,Size,StartSector,EndSector,InSlices");
    let mut container = match open_container(&input) {
        Ok(c) => c,
        Err(e) => return Ok(report_error(quiet, &e)),
    };
    let sector = |s: i64| if s > 0 { s.to_string() } else { "N/A".into() };
    let result = xdvdfs::file_info(&mut container, |f| {
        let kind = if f.is_file { "F" } else { "D" };
        let _ =
            writeln!(out, "{kind},{},{},{},{},N/A", f.filename, f.size, sector(f.start_sector), sector(f.end_sector));
    });
    let _ = out.flush();
    if let Err(e) = result {
        return Ok(report_error(quiet, &e.to_string()));
    }
    if !quiet {
        println!();
        if !o.get("o").is_empty() {
            println!("Info saved to: {}", o.get("o"));
        }
        println!("Info completed.");
    }
    Ok(0)
}

fn checksum(o: &Parsed) -> ActionResult {
    let quiet = o.flag("q");
    if o.get("i").is_empty() {
        return Err("Input file not specified.".into());
    }
    let input = full_path(&o.get("i"));
    if !input.is_file() {
        return Err("Input file does not exist.".into());
    }
    let mut out = output_writer(&o.get("o")).map_err(|e| e.to_string())?;
    if !quiet {
        print_slices("Calculating Checksum From:", &input);
        println!("Calculating Checksums...");
    }
    let mut container = match open_container(&input) {
        Ok(c) => c,
        Err(e) => return Ok(report_error(quiet, &e)),
    };
    let mut line = ProgressLine::unpadded(quiet);
    let mut report = |p: f32| line.update(p);
    let mut progress = Progress::new(Some(&mut report), None);
    let hash = match convert::checksum(&mut container, &mut progress) {
        Ok(h) => h,
        Err(e) => return Ok(report_error(quiet, &e.to_string())),
    };
    if o.get("o").is_empty() {
        println!("\rSHA256 = {hash}");
    } else {
        let _ = writeln!(out, "{hash}");
    }
    let _ = out.flush();
    if !quiet {
        println!();
        if !o.get("o").is_empty() {
            println!("Checksum saved to: {}", o.get("o"));
        }
        println!("Checksum completed.");
    }
    Ok(0)
}

fn xbe_info(o: &Parsed) -> ActionResult {
    let quiet = o.flag("q");
    if o.get("i").is_empty() {
        return Err("Input file not specified.".into());
    }
    let input = full_path(&o.get("i"));
    if !input.is_file() {
        return Err("Input file does not exist.".into());
    }
    let mut out = output_writer(&o.get("o")).map_err(|e| e.to_string())?;
    if !quiet {
        print_slices("Extracting XBE Info From:", &input);
        println!();
        print!("Processing...");
    }
    let result = (|| -> Result<xbe::XbeCertificate, String> {
        let mut container = open_container(&input)?;
        let (data, kind) = xdvdfs::read_default(&mut container).map_err(|_| "Unable to extract XBE from container.")?;
        if !quiet {
            println!("\rProcessing... Complete");
        }
        if kind != ContainerType::XboxOriginal {
            return Err("Input is not an Xbox Original disk image.".into());
        }
        xbe::read_certificate(&data).map_err(|_| "Unable to extract XBE certificate.".into())
    })();
    let cert = match result {
        Ok(c) => c,
        Err(e) => return Ok(report_error(quiet, &e)),
    };
    let lines = [
        "XBE Certificate Information:".to_string(),
        "============================".to_string(),
        format!("Title ID: {:08X}", cert.title_id),
        format!("Title Name: {}", cert.title()),
        format!("Game Region: {}", cert.region_string()),
        format!("Version: {:08X}", cert.version),
        format!("Allowed Media: {}", xbe::allowed_media_to_string(cert.allowed_media)),
        format!("Game Ratings: {:08X}", cert.game_ratings),
        format!("Disk Number: {}", cert.disk_number),
        format!("Time Date: {:08X}", cert.time_date),
    ];
    for line in lines {
        let _ = writeln!(out, "{line}");
    }
    let _ = out.flush();
    if !quiet {
        if o.get("o").is_empty() {
            println!("\nXbeInfo completed.");
        } else {
            println!("XBE info saved to: {}", o.get("o"));
        }
    }
    Ok(0)
}
