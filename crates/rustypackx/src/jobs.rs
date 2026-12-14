//! Background Process / Scan Output / Attach Update runs and their progress dialog.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use rustypackx_core::log::Reporter;
use rustypackx_core::repacker::{FileOutcome, LOG_FILE, Repacker, SaveTarget, find_inputs};
use rustypackx_core::{
    Config, GameData, LogLevel, LogMessage, ProgressInfo, attach, format_bytes, format_elapsed, scanner,
};

use crate::app::{ACCENT, open_folder};
use crate::taskbar::TaskbarState;

/// What the job window asks the app to do.
pub enum JobAction {
    None,
    /// Closed after finishing; carries the updated database for Process / Scan.
    Closed(Option<Vec<GameData>>),
    /// Closed, and Process these files again.
    Retry(Option<Vec<GameData>>, Vec<PathBuf>),
}

/// Seconds of byte samples used for the speed.
const SPEED_WINDOW: f32 = 5.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Process,
    Scan,
    AttachUpdate,
}

impl JobKind {
    fn title(self) -> &'static str {
        match self {
            Self::Process => "Process",
            Self::Scan => "Scan Output",
            Self::AttachUpdate => "Attach Update",
        }
    }

    fn log_file(self) -> &'static str {
        match self {
            Self::Process => LOG_FILE,
            Self::Scan => "ScanLog.txt",
            Self::AttachUpdate => "AttachUpdateLog.txt",
        }
    }
}

enum Event {
    Log(LogMessage),
    Progress(ProgressInfo),
    Outcomes(Vec<FileOutcome>),
    /// The run ended; carries the updated database for Process / Scan.
    Finished(Option<Vec<GameData>>),
}

pub struct Job {
    kind: JobKind,
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    log: Vec<LogMessage>,
    progress: ProgressInfo,
    started: Instant,
    elapsed: Option<Duration>,
    result: Option<Option<Vec<GameData>>>,
    close_requested: bool,
    outcomes: Vec<FileOutcome>,
    /// Recent (time, bytes done) samples for the speed and time left.
    samples: VecDeque<(Instant, u64)>,
    output_root: PathBuf,
    /// Set once when the run ends, for the app to call attention to it.
    finished_unseen: bool,
}

impl Job {
    pub fn start(
        kind: JobKind,
        games: Vec<GameData>,
        config: Config,
        section: Option<String>,
        files: Option<Vec<PathBuf>>,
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
            let mut reporter = Reporter::new(&mut on_log, &mut on_progress, Some(PathBuf::from(kind.log_file())));
            let result = match kind {
                JobKind::Process => {
                    let files =
                        files.unwrap_or_else(|| find_inputs(Path::new(&config.input_path), config.recurse_input));
                    let outcomes =
                        Repacker::new(&mut reporter, &thread_cancel, section.as_deref(), SaveTarget::Default)
                            .run_files(&files, &mut games, &config);
                    let _ = tx.send(Event::Outcomes(outcomes));
                    Some(games)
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
            result: None,
            close_requested: false,
            outcomes: Vec::new(),
            samples: VecDeque::new(),
            output_root,
            finished_unseen: false,
        }
    }

    /// True once, when the run has just ended.
    pub fn take_finished(&mut self) -> bool {
        std::mem::take(&mut self.finished_unseen)
    }

    fn failed(&self) -> Vec<&FileOutcome> {
        self.outcomes.iter().filter(|o| o.level == LogLevel::Error).collect()
    }

    pub fn taskbar_state(&self) -> TaskbarState {
        let p = &self.progress;
        let fraction = if p.bytes_total > 0 { p.bytes_done as f32 / p.bytes_total as f32 } else { p.progress1 };
        if self.running() {
            if p.bytes_total == 0 && p.progress1 == 0.0 { TaskbarState::Busy } else { TaskbarState::Progress(fraction) }
        } else if !self.failed().is_empty() || self.log.iter().any(|m| m.level == LogLevel::Error) {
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

    fn running(&self) -> bool {
        self.result.is_none()
    }

    fn pump(&mut self) {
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
                Event::Outcomes(outcomes) => self.outcomes = outcomes,
                Event::Finished(games) => {
                    self.result = Some(games);
                    self.elapsed = Some(self.started.elapsed());
                    self.finished_unseen = true;
                }
            }
        }
    }

    fn summary(&self) -> String {
        let count = |level| self.log.iter().filter(|m| m.level == level).count();
        format!(
            "Totals: Warnings = {}, Errors = {}, Skipped = {}, Missing = {}, Completed = {}",
            count(LogLevel::Warning),
            count(LogLevel::Error),
            count(LogLevel::Skipped),
            count(LogLevel::NotFound),
            count(LogLevel::Completed)
        )
    }

    /// Draws the dialog.
    pub fn ui(&mut self, ctx: &egui::Context) -> JobAction {
        self.pump();
        if self.close_requested && !self.running() {
            return JobAction::Closed(self.result.take().flatten());
        }
        let mut retry = false;
        if self.running() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        let screen = ctx.content_rect();
        let size = egui::vec2(720.0f32.min(screen.width() - 40.0), 480.0f32.min(screen.height() - 40.0));
        egui::Modal::new(egui::Id::unique("job")).show(ctx, |ui| {
            ui.set_width(size.x);
            ui.set_height(size.y);
            ui.heading(self.kind.title());
            ui.add_space(6.0);
            if !self.running() && !self.outcomes.is_empty() {
                retry = self.results_ui(ui);
            } else {
                let rate = self.rate_text();
                for (i, (text, value)) in [
                    (&self.progress.progress1_text, self.progress.progress1),
                    (&self.progress.progress2_text, self.progress.progress2),
                ]
                .into_iter()
                .enumerate()
                {
                    ui.horizontal(|ui| {
                        ui.label(if text.is_empty() { " " } else { text.as_str() });
                        if i == 0
                            && let Some(rate) = &rate
                        {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(rate).weak());
                            });
                        }
                    });
                    let value = if i == 0 && self.progress.bytes_total > 0 {
                        self.progress.bytes_done as f32 / self.progress.bytes_total as f32
                    } else {
                        value
                    };
                    ui.add(egui::ProgressBar::new(value.clamp(0.0, 1.0)).show_percentage().fill(ACCENT));
                }
            }
            ui.add_space(8.0);

            let footer = 70.0;
            let log_height = (ui.available_height() - footer).max(80.0);
            egui::Frame::group(ui.style()).stroke(egui::Stroke::new(2.0, ACCENT)).show(ui, |ui| {
                ui.set_height(log_height);
                TableBuilder::new(ui)
                    .striped(true)
                    .stick_to_bottom(true)
                    .column(Column::exact(70.0))
                    .column(Column::exact(80.0))
                    .column(Column::remainder().clip(true))
                    .max_scroll_height(log_height)
                    .header(20.0, |mut h| {
                        for title in ["Time", "Level", "Message"] {
                            h.col(|ui| {
                                ui.strong(title);
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(18.0, self.log.len(), |mut row| {
                            let m = &self.log[row.index()];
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

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(self.summary());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let elapsed = self.elapsed.unwrap_or_else(|| self.started.elapsed());
                    ui.label(format!("Total Time: {}", format_elapsed(elapsed)));
                });
            });
            ui.horizontal(|ui| {
                let cancelling = self.running() && self.cancel.load(Ordering::Relaxed);
                let label = if !self.running() {
                    "Close"
                } else if cancelling {
                    "Cancelling..."
                } else {
                    "Cancel"
                };
                if ui.add_enabled(!cancelling, egui::Button::new(label)).clicked() {
                    self.cancel.store(true, Ordering::Relaxed);
                    self.close_requested = true;
                }
                if ui.button("Copy Log").clicked() {
                    let text: String = self.log.iter().map(LogMessage::to_log_format).collect();
                    ui.ctx().copy_text(text);
                }
            });
        });
        if retry {
            let files = self.failed().iter().map(|o| o.input.clone()).collect();
            return JobAction::Retry(self.result.take().flatten(), files);
        }
        JobAction::None
    }

    /// End-of-run summary for Process. Returns true when Retry was clicked.
    fn results_ui(&self, ui: &mut egui::Ui) -> bool {
        let count = |level| self.outcomes.iter().filter(|o| o.level == level).count();
        let failed = self.failed();
        let cancelled = count(LogLevel::Info);
        let dark = ui.visuals().dark_mode;
        let visuals = ui.visuals().clone();
        ui.horizontal_wrapped(|ui| {
            for (n, text, level) in [
                (count(LogLevel::Completed), "completed", LogLevel::Completed),
                (failed.len(), "failed", LogLevel::Error),
                (count(LogLevel::Skipped), "skipped", LogLevel::Skipped),
                (count(LogLevel::NotFound), "not in the list", LogLevel::NotFound),
                (cancelled, "cancelled", LogLevel::Info),
            ] {
                if n > 0 {
                    let icon = match level {
                        LogLevel::Completed => "✔",
                        LogLevel::Error => "✖",
                        _ => "●",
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
        if !done.is_empty() {
            let input: u64 = done.iter().map(|o| o.input_bytes).sum();
            let output: u64 = done.iter().map(|o| o.output_bytes).sum();
            let mut text = format!("{} in → {} out", format_bytes(input), format_bytes(output));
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
        let mut retry = false;
        ui.horizontal(|ui| {
            if ui.button("📂 Open Output Folder").clicked() {
                let folder = match done.as_slice() {
                    [one] => one.output_folder.clone().unwrap_or_else(|| self.output_root.clone()),
                    _ => self.output_root.clone(),
                };
                open_folder(&folder);
            }
            if !failed.is_empty() {
                retry = ui.button(format!("⟳ Retry {} Failed", failed.len())).clicked();
            }
        });
        if !failed.is_empty() {
            egui::CollapsingHeader::new(
                RichText::new(format!("Failed ({})", failed.len())).color(level_color(LogLevel::Error, &visuals)),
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
        retry
    }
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
