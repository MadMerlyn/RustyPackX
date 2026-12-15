//! Background Process / Scan Output / Attach Update runs, shown in a docked panel.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use rustypackx_core::inspect;
use rustypackx_core::log::Reporter;
use rustypackx_core::repacker::{FileOutcome, LOG_FILE, Repacker, SaveTarget, find_inputs, input_size};
use rustypackx_core::{
    Config, GameData, LogLevel, LogMessage, ProgressInfo, attach, format_bytes, format_elapsed, scanner,
};

use crate::app::{ACCENT, open_folder};
use crate::taskbar::TaskbarState;

/// What a run's panel asks the app to do.
pub enum JobAction {
    None,
    /// Process these files again.
    Retry(Vec<PathBuf>),
    /// Verify these output images.
    Verify(Vec<PathBuf>),
}

/// Folder for the run log files (tests point it at a temp folder); default: the working folder.
pub static LOG_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Seconds of byte samples used for the speed.
const SPEED_WINDOW: f32 = 5.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Process,
    Scan,
    AttachUpdate,
    /// Read every sector of images.
    Verify,
    /// Work out ISO checksums for list entries.
    FillCrc,
}

impl JobKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Process => "Process",
            Self::Scan => "Scan Output",
            Self::AttachUpdate => "Attach Update",
            Self::Verify => "Verify",
            Self::FillCrc => "Fill CRCs",
        }
    }

    fn log_file(self) -> &'static str {
        match self {
            Self::Process => LOG_FILE,
            Self::Scan => "ScanLog.txt",
            Self::AttachUpdate => "AttachUpdateLog.txt",
            Self::Verify => "VerifyLog.txt",
            Self::FillCrc => "CrcLog.txt",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LogFilter {
    All,
    Problems,
    Errors,
}

enum Event {
    Log(LogMessage),
    Progress(ProgressInfo),
    /// One Process / Verify input finished.
    Outcome(FileOutcome),
    /// Fill CRCs worked out a checksum for a list entry.
    Crc(usize, String),
    /// The run ended; carries the updated list for Scan.
    Finished(Option<Vec<GameData>>),
}

pub struct Job {
    pub kind: JobKind,
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    log: Vec<LogMessage>,
    progress: ProgressInfo,
    started: Instant,
    elapsed: Option<Duration>,
    finished: bool,
    /// Scan's updated list, until the app takes it.
    result: Option<Vec<GameData>>,
    outcomes: Vec<FileOutcome>,
    /// How many outcomes the app has taken.
    outcomes_taken: usize,
    crcs: Vec<(usize, String)>,
    /// Recent (time, bytes done) samples for the speed and time left.
    samples: VecDeque<(Instant, u64)>,
    output_root: PathBuf,
    /// Set once when the run ends, for the app to call attention to it.
    finished_unseen: bool,
    log_filter: LogFilter,
    log_search: String,
}

impl Job {
    pub fn start(
        kind: JobKind,
        games: Vec<GameData>,
        config: Config,
        section: Option<String>,
        files: Option<Vec<PathBuf>>,
        // For Fill CRCs: the list entry of each file.
        targets: Vec<usize>,
        ctx: egui::Context,
    ) -> Self {
        let output_root = PathBuf::from(&config.output_path);
        let (tx, events) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = cancel.clone();
        std::thread::spawn(move || {
            let mut games = games;
            let log_tx = tx.clone();
            let log_ctx = ctx.clone();
            let mut on_log = move |m: LogMessage| {
                let _ = log_tx.send(Event::Log(m));
                log_ctx.request_repaint();
            };
            let progress_tx = tx.clone();
            let progress_ctx = ctx.clone();
            let mut last_sent = Instant::now() - Duration::from_secs(1);
            let mut last = ProgressInfo::default();
            let mut on_progress = move |p: &ProgressInfo| {
                // Throttle to ~30 updates a second, but always send text changes.
                let text_changed = p.progress1_text != last.progress1_text || p.progress2_text != last.progress2_text;
                if text_changed || last_sent.elapsed() > Duration::from_millis(33) || p.progress2 >= 1.0 {
                    last = p.clone();
                    last_sent = Instant::now();
                    let _ = progress_tx.send(Event::Progress(p.clone()));
                    progress_ctx.request_repaint();
                }
            };
            let mut reporter = Reporter::new(
                &mut on_log,
                &mut on_progress,
                Some(LOG_DIR.get().map_or_else(|| PathBuf::from(kind.log_file()), |d| d.join(kind.log_file()))),
            );
            let result = match kind {
                JobKind::Process => {
                    let files =
                        files.unwrap_or_else(|| find_inputs(Path::new(&config.input_path), config.recurse_input));
                    let outcome_tx = tx.clone();
                    let mut on_outcome = move |o: &FileOutcome| {
                        let _ = outcome_tx.send(Event::Outcome(o.clone()));
                    };
                    // The app records finished games in RepackList.json itself, so that saving never
                    // writes the user's unsaved edits from this run's copy of the list.
                    Repacker::new(&mut reporter, &thread_cancel, section.as_deref(), SaveTarget::None)
                        .on_outcome(&mut on_outcome)
                        .run_files(&files, &mut games, &config);
                    None
                }
                JobKind::Scan => {
                    scanner::scan_output(&mut games, section.as_deref(), &config, &mut reporter, &thread_cancel)
                        .then_some(games)
                }
                JobKind::AttachUpdate => {
                    let selected: Vec<GameData> =
                        games.into_iter().filter(|g| g.in_section(section.as_deref())).collect();
                    attach::update_attaches(&selected, &config, &mut reporter, &thread_cancel);
                    None
                }
                JobKind::Verify => {
                    verify_files(&files.unwrap_or_default(), &mut reporter, &thread_cancel, &mut |o| {
                        let _ = tx.send(Event::Outcome(o));
                    });
                    None
                }
                JobKind::FillCrc => {
                    let files = files.unwrap_or_default();
                    let n = files.len();
                    for (i, (file, &game)) in files.iter().zip(&targets).enumerate() {
                        if thread_cancel.load(Ordering::Relaxed) {
                            reporter.log(LogLevel::Info, "Cancelled.");
                            break;
                        }
                        let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        reporter.set_overall(i as f32 / n.max(1) as f32, format!("Checksum {} of {n}", i + 1));
                        let title = games.get(game).map(|g| g.title_name.clone()).unwrap_or_default();
                        let result = {
                            let mut progress = |p: f32| reporter.set_current(p, format!("Reading '{name}'..."));
                            inspect::source_crc(file, &mut progress, &thread_cancel)
                        };
                        match result {
                            Ok(crc) => {
                                let crc = format!("{crc:08X}");
                                reporter.log(LogLevel::Completed, format!("{title}: {crc} (from '{name}')."));
                                let _ = tx.send(Event::Crc(game, crc));
                            }
                            Err(e) => reporter.log(LogLevel::Error, format!("{title}: {e}")),
                        }
                    }
                    reporter.progress.progress1 = 1.0;
                    reporter.send();
                    None
                }
            };
            drop(reporter);
            let _ = tx.send(Event::Finished(result));
            ctx.request_repaint();
        });
        Self {
            kind,
            events,
            cancel,
            log: Vec::new(),
            progress: ProgressInfo::default(),
            started: Instant::now(),
            elapsed: None,
            finished: false,
            result: None,
            outcomes: Vec::new(),
            outcomes_taken: 0,
            crcs: Vec::new(),
            samples: VecDeque::new(),
            output_root,
            finished_unseen: false,
            log_filter: LogFilter::All,
            log_search: String::new(),
        }
    }

    /// True once, when the run has just ended.
    pub fn take_finished(&mut self) -> bool {
        std::mem::take(&mut self.finished_unseen)
    }

    /// Outcomes that arrived since the last call.
    pub fn take_new_outcomes(&mut self) -> Vec<FileOutcome> {
        let new = self.outcomes[self.outcomes_taken..].to_vec();
        self.outcomes_taken = self.outcomes.len();
        new
    }

    /// Checksums Fill CRCs worked out since the last call: (list index, CRC).
    pub fn take_new_crcs(&mut self) -> Vec<(usize, String)> {
        std::mem::take(&mut self.crcs)
    }

    /// Scan's updated list, once.
    pub fn take_result(&mut self) -> Option<Vec<GameData>> {
        self.result.take()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    fn cancelling(&self) -> bool {
        self.running() && self.cancel.load(Ordering::Relaxed)
    }

    fn failed(&self) -> Vec<&FileOutcome> {
        self.outcomes.iter().filter(|o| o.level == LogLevel::Error).collect()
    }

    fn has_errors(&self) -> bool {
        !self.failed().is_empty() || self.log.iter().any(|m| m.level == LogLevel::Error)
    }

    /// Overall progress, by bytes when known.
    pub fn fraction(&self) -> f32 {
        let p = &self.progress;
        if !self.running() {
            1.0
        } else if p.bytes_total > 0 {
            p.bytes_done as f32 / p.bytes_total as f32
        } else {
            p.progress1
        }
    }

    pub fn taskbar_state(&self) -> TaskbarState {
        let p = &self.progress;
        if self.running() {
            if p.bytes_total == 0 && p.progress1 == 0.0 {
                TaskbarState::Busy
            } else {
                TaskbarState::Progress(self.fraction())
            }
        } else if self.has_errors() {
            TaskbarState::Error(1.0)
        } else {
            TaskbarState::Progress(1.0)
        }
    }

    /// Bytes per second over the last few seconds.
    fn speed(&self) -> Option<f64> {
        let (&(t0, b0), &(t1, b1)) = (self.samples.front()?, self.samples.back()?);
        let secs = t1.duration_since(t0).as_secs_f64();
        (secs >= 1.0 && b1 > b0).then(|| (b1 - b0) as f64 / secs)
    }

    /// "1.2 GB of 8.4 GB · 85.0 MB/s · about 2 min left"
    fn rate_text(&self) -> Option<String> {
        let p = &self.progress;
        if p.bytes_total == 0 {
            return None;
        }
        let mut text = format!("{} of {}", format_bytes(p.bytes_done), format_bytes(p.bytes_total));
        if self.running()
            && let Some(speed) = self.speed()
        {
            text.push_str(&format!(" · {}/s", format_bytes(speed as u64)));
            let left = p.bytes_total.saturating_sub(p.bytes_done) as f64 / speed;
            text.push_str(&format!(" · {}", format_time_left(left)));
        }
        Some(text)
    }

    /// One line for the panel header: "Processing 3 of 12 · 85 MB/s · about 2 min left" or the result.
    pub fn status_line(&self) -> String {
        if self.running() {
            let mut parts = vec![if self.progress.progress1_text.is_empty() {
                "Starting...".to_string()
            } else {
                self.progress.progress1_text.clone()
            }];
            if let Some(rate) = self.rate_text() {
                parts.push(rate);
            }
            if self.cancelling() {
                parts.push("cancelling...".into());
            }
            return parts.join(" · ");
        }
        let elapsed = format_elapsed(self.elapsed.unwrap_or_default());
        if self.outcomes.is_empty() {
            let errors = self.log.iter().filter(|m| m.level == LogLevel::Error).count();
            return if errors > 0 {
                format!("Finished with {errors} errors in {elapsed}")
            } else {
                format!("Finished in {elapsed}")
            };
        }
        let count = |level| self.outcomes.iter().filter(|o| o.level == level).count();
        let mut text = format!("Finished in {elapsed}: {} completed", count(LogLevel::Completed));
        let failed = count(LogLevel::Error);
        if failed > 0 {
            text.push_str(&format!(", {failed} failed"));
        }
        text
    }

    pub fn running(&self) -> bool {
        !self.finished
    }

    /// Takes in what the worker thread sent. Call every frame.
    pub fn pump(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Log(m) => self.log.push(m),
                Event::Progress(p) => {
                    let now = Instant::now();
                    if p.bytes_done < self.samples.back().map_or(0, |s| s.1) {
                        self.samples.clear();
                    }
                    self.samples.push_back((now, p.bytes_done));
                    while self.samples.len() > 2 && now.duration_since(self.samples[0].0).as_secs_f32() > SPEED_WINDOW {
                        self.samples.pop_front();
                    }
                    self.progress = p;
                }
                Event::Outcome(outcome) => self.outcomes.push(outcome),
                Event::Crc(game, crc) => self.crcs.push((game, crc)),
                Event::Finished(games) => {
                    self.result = games;
                    self.finished = true;
                    self.elapsed = Some(self.started.elapsed());
                    self.finished_unseen = true;
                }
            }
        }
    }

    fn summary(&self) -> String {
        let count = |level| self.log.iter().filter(|m| m.level == level).count();
        format!(
            "Warnings {} · Errors {} · Skipped {} · Missing {} · Completed {}",
            count(LogLevel::Warning),
            count(LogLevel::Error),
            count(LogLevel::Skipped),
            count(LogLevel::NotFound),
            count(LogLevel::Completed)
        )
    }

    fn log_visible(&self, m: &LogMessage) -> bool {
        let level_ok = match self.log_filter {
            LogFilter::All => true,
            LogFilter::Problems => {
                matches!(m.level, LogLevel::Warning | LogLevel::Error | LogLevel::NotFound | LogLevel::Skipped)
            }
            LogFilter::Errors => m.level == LogLevel::Error,
        };
        if !level_ok || (self.log_filter != LogFilter::All && m.level == LogLevel::None) {
            return false;
        }
        self.log_search.is_empty() || m.message.to_lowercase().contains(&self.log_search.to_lowercase())
    }

    /// The expanded panel: progress (or the results), the log and its filters.
    pub fn body_ui(&mut self, ui: &mut egui::Ui) -> JobAction {
        if self.running() {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        let mut action = JobAction::None;
        if !self.running() && !self.outcomes.is_empty() {
            action = self.results_ui(ui);
        } else if self.running() {
            for (i, (text, value)) in [
                (&self.progress.progress1_text, self.fraction()),
                (&self.progress.progress2_text, self.progress.progress2),
            ]
            .into_iter()
            .enumerate()
            {
                ui.horizontal(|ui| {
                    ui.label(if text.is_empty() { " " } else { text.as_str() });
                    if i == 0
                        && let Some(rate) = self.rate_text()
                    {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(rate).weak());
                        });
                    }
                });
                ui.add(egui::ProgressBar::new(value.clamp(0.0, 1.0)).show_percentage().fill(ACCENT));
            }
        }
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.label("Log");
            for (filter, label) in
                [(LogFilter::All, "All"), (LogFilter::Problems, "Problems"), (LogFilter::Errors, "Errors")]
            {
                ui.selectable_value(&mut self.log_filter, filter, label);
            }
            ui.add(egui::TextEdit::singleline(&mut self.log_search).hint_text("Filter messages").desired_width(200.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Copy Log").clicked() {
                    let text: String = self.log.iter().map(LogMessage::to_log_format).collect();
                    ui.ctx().copy_text(text);
                }
                let elapsed = self.elapsed.unwrap_or_else(|| self.started.elapsed());
                ui.label(RichText::new(format!("{} · {}", self.summary(), format_elapsed(elapsed))).weak());
            });
        });

        let rows: Vec<usize> = (0..self.log.len()).filter(|&i| self.log_visible(&self.log[i])).collect();
        let log_height = ui.available_height().max(60.0);
        egui::Frame::group(ui.style()).stroke(egui::Stroke::new(1.0, ACCENT)).show(ui, |ui| {
            // Leave room for the frame margins, so the log never pushes the panel taller.
            ui.set_height(log_height - 18.0);
            TableBuilder::new(ui)
                .id_salt("run-log")
                .striped(true)
                .stick_to_bottom(true)
                .column(Column::exact(70.0))
                .column(Column::exact(80.0))
                .column(Column::remainder().clip(true))
                .max_scroll_height(log_height - 36.0)
                .header(18.0, |mut h| {
                    for title in ["Time", "Level", "Message"] {
                        h.col(|ui| {
                            ui.strong(title);
                        });
                    }
                })
                .body(|body| {
                    body.rows(18.0, rows.len(), |mut row| {
                        let m = &self.log[rows[row.index()]];
                        let blank = m.level == LogLevel::None;
                        row.col(|ui| {
                            if !blank {
                                ui.label(m.time_string());
                            }
                        });
                        row.col(|ui| {
                            if !blank {
                                ui.label(RichText::new(m.level.as_str()).color(level_color(m.level, ui.visuals())));
                            }
                        });
                        row.col(|ui| {
                            ui.label(&m.message).on_hover_text(&m.message);
                        });
                    });
                });
        });

        action
    }

    /// Cancel / Close button text for the header.
    pub fn stop_label(&self) -> Option<&'static str> {
        if !self.running() {
            None
        } else if self.cancelling() {
            Some("Cancelling...")
        } else {
            Some("Cancel")
        }
    }

    /// End-of-run summary for Process and Verify.
    fn results_ui(&self, ui: &mut egui::Ui) -> JobAction {
        let process = self.kind == JobKind::Process;
        let count = |level| self.outcomes.iter().filter(|o| o.level == level).count();
        let failed = self.failed();
        let cancelled = count(LogLevel::Info);
        let dark = ui.visuals().dark_mode;
        let visuals = ui.visuals().clone();
        ui.horizontal_wrapped(|ui| {
            for (n, text, level) in [
                (count(LogLevel::Completed), if process { "completed" } else { "verified OK" }, LogLevel::Completed),
                (failed.len(), if process { "failed" } else { "with problems" }, LogLevel::Error),
                (count(LogLevel::Skipped), "skipped", LogLevel::Skipped),
                (count(LogLevel::NotFound), "not in the list", LogLevel::NotFound),
                (cancelled, "cancelled", LogLevel::Info),
            ] {
                if n > 0 {
                    let icon = match level {
                        LogLevel::Completed => "✔",
                        LogLevel::Error => "✖",
                        _ => "⏺",
                    };
                    ui.label(
                        RichText::new(format!("{icon} {n} {text}"))
                            .strong()
                            .size(16.0)
                            .color(level_color(level, &visuals)),
                    );
                    ui.add_space(12.0);
                }
            }
        });
        let done: Vec<&FileOutcome> = self.outcomes.iter().filter(|o| o.level == LogLevel::Completed).collect();
        if process && !done.is_empty() {
            let input: u64 = done.iter().map(|o| o.input_bytes).sum();
            let output: u64 = done.iter().map(|o| o.output_bytes).sum();
            let mut text = format!("{} in ➡ {} out", format_bytes(input), format_bytes(output));
            if output < input && input > 0 {
                let saved = input - output;
                text.push_str(&format!(
                    " · saved {} ({:.0}%)",
                    format_bytes(saved),
                    saved as f64 * 100.0 / input as f64
                ));
            }
            ui.label(text);
        }
        let mut action = JobAction::None;
        ui.horizontal(|ui| {
            if !process {
                return;
            }
            if ui.button("📂 Open Output Folder").clicked() {
                let folder = match done.as_slice() {
                    [one] => one.output_folder.clone().unwrap_or_else(|| self.output_root.clone()),
                    _ => self.output_root.clone(),
                };
                open_folder(&folder);
            }
            let images: Vec<PathBuf> =
                done.iter().filter_map(|o| o.output_folder.as_deref()).flat_map(inspect::output_images).collect();
            if !images.is_empty()
                && ui
                    .button(format!("🔍 Verify Output{}", if images.len() == 1 { "" } else { "s" }))
                    .on_hover_text("Read every sector of the images this run wrote")
                    .clicked()
            {
                action = JobAction::Verify(images);
            }
            if !failed.is_empty() && ui.button(format!("⟳ Retry {} Failed", failed.len())).clicked() {
                action = JobAction::Retry(failed.iter().map(|o| o.input.clone()).collect());
            }
        });
        if !failed.is_empty() {
            egui::CollapsingHeader::new(
                RichText::new(format!("{} ({})", if process { "Failed" } else { "Problems" }, failed.len()))
                    .color(level_color(LogLevel::Error, &visuals)),
            )
            .default_open(failed.len() <= 3)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(90.0).show(ui, |ui| {
                    for o in &failed {
                        let name = o.input.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        ui.horizontal(|ui| {
                            ui.strong(name);
                            ui.label(RichText::new(&o.message).color(if dark {
                                Color32::LIGHT_GRAY
                            } else {
                                Color32::DARK_GRAY
                            }));
                        });
                    }
                });
            });
        }
        action
    }
}

/// Verify run: reads every sector of each image, one outcome per image.
fn verify_files(
    files: &[PathBuf],
    reporter: &mut Reporter,
    cancel: &AtomicBool,
    on_outcome: &mut dyn FnMut(FileOutcome),
) {
    let sizes: Vec<u64> = files.iter().map(|f| input_size(f)).collect();
    reporter.progress.bytes_total = sizes.iter().sum();
    let mut base = 0;
    for (i, file) in files.iter().enumerate() {
        let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        reporter.begin_item(base, sizes[i]);
        reporter.set_overall(i as f32 / files.len() as f32, format!("Verifying {} of {}", i + 1, files.len()));
        reporter.log(LogLevel::Info, format!("Verifying '{name}'..."));
        let result = {
            let mut progress = |p: f32| reporter.set_current(p, "Reading sectors...");
            inspect::verify(file, &mut progress, cancel)
        };
        let (level, message) = match result {
            Ok(r) if r.cancelled => (LogLevel::Info, "Cancelled.".to_string()),
            Ok(r) if r.ok() => {
                (LogLevel::Completed, format!("'{name}': all {} sectors read, CRC32 {}.", r.sectors, r.crc_string()))
            }
            Ok(r) => {
                (LogLevel::Error, format!("'{name}': {} of {} sectors unreadable.", r.unreadable_count, r.sectors))
            }
            Err(e) => (LogLevel::Error, format!("'{name}': {e}")),
        };
        reporter.log(level, message.clone());
        reporter.blank();
        on_outcome(FileOutcome {
            input: file.clone(),
            game: None,
            level,
            message,
            input_bytes: sizes[i],
            output_bytes: 0,
            output_folder: None,
        });
        base += sizes[i];
        if cancel.load(Ordering::Relaxed) {
            break;
        }
    }
    reporter.progress.progress1 = 1.0;
    reporter.send();
}

/// "about 3 min left", "about 1 h 20 min left", "less than a minute left"
fn format_time_left(secs: f64) -> String {
    let minutes = (secs / 60.0).round() as u64;
    match minutes {
        0 => "less than a minute left".into(),
        1..=59 => format!("about {minutes} min left"),
        _ => format!("about {} h {} min left", minutes / 60, minutes % 60),
    }
}

fn level_color(level: LogLevel, visuals: &egui::Visuals) -> Color32 {
    match level {
        LogLevel::Warning => Color32::from_rgb(255, 192, 0),
        LogLevel::Error => Color32::from_rgb(255, 64, 64),
        LogLevel::Skipped => {
            if visuals.dark_mode {
                Color32::from_rgb(255, 255, 0)
            } else {
                Color32::from_rgb(160, 140, 0)
            }
        }
        LogLevel::NotFound => Color32::from_rgb(64, 64, 255),
        LogLevel::Completed | LogLevel::Done => {
            if visuals.dark_mode {
                Color32::from_rgb(64, 255, 64)
            } else {
                Color32::from_rgb(0, 140, 0)
            }
        }
        _ => visuals.text_color(),
    }
}
