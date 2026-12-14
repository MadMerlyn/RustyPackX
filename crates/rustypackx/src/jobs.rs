//! Background Process / Scan Output / Attach Update runs and their progress dialog.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use rustypackx_core::log::Reporter;
use rustypackx_core::repacker::{LOG_FILE, Repacker, SaveTarget};
use rustypackx_core::{Config, GameData, LogLevel, LogMessage, ProgressInfo, attach, format_elapsed, scanner};

use crate::app::ACCENT;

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
}

impl Job {
    pub fn start(
        kind: JobKind,
        games: Vec<GameData>,
        config: Config,
        section: Option<String>,
        ctx: egui::Context,
    ) -> Self {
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
                    Repacker::new(&mut reporter, &thread_cancel, section.as_deref(), SaveTarget::Default)
                        .run(&mut games, &config);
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
        }
    }

    fn running(&self) -> bool {
        self.result.is_none()
    }

    fn pump(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Log(m) => self.log.push(m),
                Event::Progress(p) => self.progress = p,
                Event::Finished(games) => {
                    self.result = Some(games);
                    self.elapsed = Some(self.started.elapsed());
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

    /// Draws the dialog. Returns `Some(result)` once closed after the run has finished.
    pub fn ui(&mut self, ctx: &egui::Context) -> Option<Option<Vec<GameData>>> {
        self.pump();
        if self.close_requested && !self.running() {
            return self.result.take();
        }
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
            for (text, value) in [
                (&self.progress.progress1_text, self.progress.progress1),
                (&self.progress.progress2_text, self.progress.progress2),
            ] {
                ui.label(if text.is_empty() { " " } else { text.as_str() });
                ui.add(egui::ProgressBar::new(value.clamp(0.0, 1.0)).show_percentage().fill(ACCENT));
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
        None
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
