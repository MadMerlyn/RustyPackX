//! The pre-flight dialog shown before Process: which files match which games, and where they will go.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use rustypackx_core::preflight::{self, PlanItem, PlanStatus, XbeIdentity};
use rustypackx_core::repacker::output_names;
use rustypackx_core::{Config, GameData, format_bytes};

use crate::app::ACCENT;

enum Event {
    Progress(usize, usize),
    Done(Result<Vec<PlanItem>, String>),
}

pub enum PlanAction {
    None,
    Close,
    /// Run Process on these input files.
    Process(Vec<PathBuf>),
    /// Tick these database entries for processing.
    Tick(Vec<usize>),
    /// Open the "Add to list" form for this image.
    AddGame(XbeIdentity, PathBuf),
}

pub struct PlanCheck {
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    progress: (usize, usize),
    result: Option<Result<Vec<PlanItem>, String>>,
    output_root: PathBuf,
    input_root: PathBuf,
    config: Config,
    /// Checking dropped files rather than the Input folder.
    dropped: bool,
}

impl PlanCheck {
    /// Checks the Input folder, or `files` when given (dropped on the window).
    pub fn start(
        games: Vec<GameData>,
        config: Config,
        section: Option<String>,
        files: Option<Vec<PathBuf>>,
        ctx: egui::Context,
    ) -> Self {
        let (tx, events) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = cancel.clone();
        let (output_root, mut input_root) = (PathBuf::from(&config.output_path), PathBuf::from(&config.input_path));
        let dropped = files.is_some();
        if let Some(first) = files.as_ref().and_then(|f| f.first()) {
            input_root = first.parent().map(PathBuf::from).unwrap_or_default();
        }
        let thread_config = config.clone();
        std::thread::spawn(move || {
            let config = thread_config;
            let progress_ctx = ctx.clone();
            let progress_tx = tx.clone();
            let mut progress = move |done, total| {
                let _ = progress_tx.send(Event::Progress(done, total));
                progress_ctx.request_repaint();
            };
            let mut result = match &files {
                Some(files) => {
                    preflight::plan_files(files, &games, &config, section.as_deref(), &mut progress, &thread_cancel)
                }
                None => preflight::plan(&games, &config, section.as_deref(), &mut progress, &thread_cancel),
            };
            if let Ok(items) = &mut result {
                items.sort_by_key(|i| status_rank(&i.status));
            }
            let _ = tx.send(Event::Done(result));
            ctx.request_repaint();
        });
        Self { events, cancel, progress: (0, 0), result: None, output_root, input_root, config, dropped }
    }

    /// Games (by list index) the check found, with their files, for the grid's "found" marks.
    pub fn found(&self) -> Vec<(usize, PathBuf)> {
        match &self.result {
            Some(Ok(items)) => items.iter().filter_map(|i| Some((i.game?, i.input.clone()))).collect(),
            _ => Vec::new(),
        }
    }

    /// Re-matches files to the list after undo / redo added or removed entries.
    pub fn resync(&mut self, games: &[GameData]) {
        let Some(Ok(items)) = &mut self.result else { return };
        let mut reassign = Vec::new();
        for item in items.iter_mut() {
            let Some(xbe) = item.xbe.clone() else { continue };
            let matches =
                |g: &GameData| g.title_id == xbe.title_id && g.region == xbe.region && g.version == xbe.version;
            if item.game.is_some_and(|i| games.get(i).is_some_and(matches)) {
                continue;
            }
            item.game = None;
            item.output = None;
            item.note = None;
            item.status = PlanStatus::NotInList;
            if let Some(i) = games.iter().position(matches) {
                reassign.push((xbe, i));
            }
        }
        for (xbe, i) in reassign {
            self.assign(&xbe, i, games);
        }
        if let Some(Ok(items)) = &mut self.result {
            items.sort_by_key(|i| status_rank(&i.status));
        }
    }

    /// A game was added to the list for `identity`: every file with that XBE now matches it.
    pub fn assign(&mut self, identity: &XbeIdentity, index: usize, games: &[GameData]) {
        let Some(Ok(items)) = &mut self.result else { return };
        let Some(game) = games.get(index) else { return };
        for item in items.iter_mut().filter(|i| i.status == PlanStatus::NotInList && i.xbe.as_ref() == Some(identity)) {
            item.game = Some(index);
            match output_names(game, &self.config) {
                Ok(names) => {
                    item.output = Some(names.image_path(&self.config));
                    item.status = if game.is_process() { PlanStatus::Ready } else { PlanStatus::Skipped };
                    if names.folder.exists() {
                        item.note = Some("Replaces the existing output folder.".into());
                    }
                }
                Err(e) => item.status = PlanStatus::Problem(e),
            }
        }
        items.sort_by_key(|i| status_rank(&i.status));
    }

    pub fn checking(&self) -> bool {
        self.result.is_none()
    }

    fn pump(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Progress(done, total) => self.progress = (done, total),
                Event::Done(result) => self.result = Some(result),
            }
        }
    }

    /// `busy`: a run is going, so Process queues instead of starting.
    pub fn ui(&mut self, ctx: &egui::Context, games: &[GameData], busy: bool) -> PlanAction {
        self.pump();
        let mut action = PlanAction::None;
        let screen = ctx.content_rect();
        let size = egui::vec2(980.0f32.min(screen.width() - 40.0), 560.0f32.min(screen.height() - 40.0));
        let modal = egui::Modal::new(egui::Id::unique("plan")).show(ctx, |ui| {
            ui.set_width(size.x);
            match &self.result {
                None => {
                    ui.heading(if self.dropped { "Checking dropped files" } else { "Checking input folder" });
                    ui.add_space(6.0);
                    let (done, total) = self.progress;
                    let text = if total == 0 {
                        "Looking for images...".to_string()
                    } else {
                        format!("Reading {} of {total}", done + 1)
                    };
                    ui.label(text);
                    let fraction = if total == 0 { 0.0 } else { done as f32 / total as f32 };
                    ui.add(egui::ProgressBar::new(fraction).fill(ACCENT).animate(total == 0));
                    ui.add_space(8.0);
                    if ui.button("Cancel").clicked() {
                        self.cancel.store(true, Ordering::Relaxed);
                        action = PlanAction::Close;
                    }
                }
                Some(Err(message)) => {
                    ui.heading("Cannot process yet");
                    ui.add_space(6.0);
                    ui.label(RichText::new(message).color(Color32::from_rgb(255, 64, 64)));
                    ui.label("Check the Input and Output folders in the Config panel.");
                    ui.add_space(8.0);
                    if ui.button("OK").clicked() {
                        action = PlanAction::Close;
                    }
                }
                Some(Ok(items)) => {
                    ui.set_height(size.y);
                    action = self.results_ui(ui, items, games, busy);
                }
            }
        });
        if modal.should_close() && matches!(action, PlanAction::None) {
            self.cancel.store(true, Ordering::Relaxed);
            action = PlanAction::Close;
        }
        if let PlanAction::Tick(indices) = &action
            && let Some(Ok(items)) = &mut self.result
        {
            for item in items.iter_mut().filter(|i| i.game.is_some_and(|g| indices.contains(&g))) {
                item.status = if item.output.is_some() {
                    PlanStatus::Ready
                } else {
                    PlanStatus::Problem("The list entry is missing names.".into())
                };
            }
            items.sort_by_key(|i| status_rank(&i.status));
        }
        action
    }

    fn results_ui(&self, ui: &mut egui::Ui, items: &[PlanItem], games: &[GameData], busy: bool) -> PlanAction {
        let mut action = PlanAction::None;
        let count = |f: &dyn Fn(&PlanStatus) -> bool| items.iter().filter(|i| f(&i.status)).count();
        let ready: Vec<&PlanItem> =
            items.iter().filter(|i| matches!(i.status, PlanStatus::Ready | PlanStatus::CheckedDuringRun)).collect();
        let ready_bytes: u64 = ready.iter().map(|i| i.size).sum();
        let skipped: Vec<usize> =
            items.iter().filter(|i| i.status == PlanStatus::Skipped).filter_map(|i| i.game).collect();

        ui.heading(if ready.is_empty() { "Nothing to process yet" } else { "Ready to process" });
        ui.add_space(4.0);
        if items.is_empty() {
            if self.dropped {
                ui.label("None of the dropped files are images or archives.");
            } else {
                ui.label(format!("No images or archives were found in '{}'.", self.input_root.display()));
            }
            ui.label("Supported: .iso, .cci, .zip, .rar, .7z. Turn on 'Traverse Input Subdirs' to look in subfolders.");
        } else {
            ui.horizontal_wrapped(|ui| {
                let dark = ui.visuals().dark_mode;
                let chip = |ui: &mut egui::Ui, n: usize, text: &str, status: &PlanStatus| {
                    if n > 0 {
                        ui.label(RichText::new(format!("⏺ {n} {text}")).color(status_color(status, dark)).strong());
                        ui.add_space(10.0);
                    }
                };
                chip(
                    ui,
                    count(&|s| *s == PlanStatus::Ready),
                    &format!("ready ({})", format_bytes(ready_bytes)),
                    &PlanStatus::Ready,
                );
                chip(
                    ui,
                    count(&|s| *s == PlanStatus::CheckedDuringRun),
                    "identified after extracting",
                    &PlanStatus::CheckedDuringRun,
                );
                chip(
                    ui,
                    count(&|s| matches!(s, PlanStatus::Problem(_))),
                    "with problems",
                    &PlanStatus::Problem(String::new()),
                );
                chip(ui, skipped.len(), "not ticked", &PlanStatus::Skipped);
                chip(ui, count(&|s| *s == PlanStatus::NotInList), "not in the list", &PlanStatus::NotInList);
            });
        }
        ui.add_space(6.0);

        let footer = 40.0;
        let table_height = (ui.available_height() - footer).max(80.0);
        egui::Frame::group(ui.style()).stroke(egui::Stroke::new(2.0, ACCENT)).show(ui, |ui| {
            ui.set_height(table_height);
            ui.set_width(ui.available_width());
            let dark = ui.visuals().dark_mode;
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::initial(150.0))
                .column(Column::initial(240.0).clip(true))
                .column(Column::initial(70.0))
                .column(Column::initial(200.0).clip(true))
                .column(Column::remainder().clip(true))
                .max_scroll_height(table_height)
                .header(20.0, |mut h| {
                    for title in ["Status", "File", "Size", "Game", "Output"] {
                        h.col(|ui| {
                            ui.strong(title);
                        });
                    }
                })
                .body(|body| {
                    body.rows(20.0, items.len(), |mut row| {
                        let item = &items[row.index()];
                        row.col(|ui| {
                            let mut text = status_label(&item.status).to_string();
                            if item.note.is_some() {
                                text.push_str("  ⚠");
                            }
                            let response = ui.label(RichText::new(text).color(status_color(&item.status, dark)));
                            let detail = match (&item.status, &item.note) {
                                (PlanStatus::Problem(m), _) => Some(m.as_str()),
                                (_, Some(note)) => Some(note.as_str()),
                                (s, None) => status_help(s),
                            };
                            if let Some(detail) = detail {
                                response.on_hover_text(detail);
                            }
                        });
                        row.col(|ui| {
                            let shown = relative(&item.input, &self.input_root);
                            ui.label(shown).on_hover_text(item.input.display().to_string());
                        });
                        row.col(|ui| {
                            ui.label(format_bytes(item.size));
                        });
                        row.col(|ui| {
                            if let Some(game) = item.game.and_then(|g| games.get(g)) {
                                ui.label(format!("{} ({})", game.title_name, game.region))
                                    .on_hover_text(format!("Title ID {} · Version {}", game.title_id, game.version));
                            } else if let (PlanStatus::NotInList, Some(xbe)) = (&item.status, &item.xbe) {
                                if ui
                                    .small_button("➕ Add to list")
                                    .on_hover_text(format!(
                                        "{} · Title ID {} · {} · Version {}",
                                        xbe.title, xbe.title_id, xbe.region, xbe.version
                                    ))
                                    .clicked()
                                {
                                    action = PlanAction::AddGame(xbe.clone(), item.input.clone());
                                }
                            } else {
                                ui.weak("—");
                            }
                        });
                        row.col(|ui| match &item.output {
                            Some(path) if item.status == PlanStatus::Ready => {
                                ui.label(relative(path, &self.output_root)).on_hover_text(path.display().to_string());
                            }
                            _ => {
                                ui.weak("—");
                            }
                        });
                    });
                });
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let files = format!("{} file{}", ready.len(), if ready.len() == 1 { "" } else { "s" });
            let label = if busy { format!("Queue {files}") } else { format!("Process {files}") };
            let button = egui::Button::new(RichText::new(label).strong()).fill(ACCENT);
            if ui.add_enabled(!ready.is_empty(), button).clicked() {
                action = PlanAction::Process(ready.iter().map(|i| i.input.clone()).collect());
            }
            if !skipped.is_empty()
                && ui
                    .button(format!("Tick {} skipped game{}", skipped.len(), if skipped.len() == 1 { "" } else { "s" }))
                    .on_hover_text("Tick these games for processing, so they are included in this run.")
                    .clicked()
            {
                action = PlanAction::Tick(skipped.clone());
            }
            if ui.button("Back").clicked() {
                action = PlanAction::Close;
            }
        });
        action
    }
}

fn relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).display().to_string()
}

fn status_rank(status: &PlanStatus) -> u8 {
    match status {
        PlanStatus::Ready => 0,
        PlanStatus::CheckedDuringRun => 1,
        PlanStatus::Problem(_) => 2,
        PlanStatus::Skipped => 3,
        PlanStatus::NotInList => 4,
    }
}

fn status_label(status: &PlanStatus) -> &'static str {
    match status {
        PlanStatus::Ready => "Ready",
        PlanStatus::CheckedDuringRun => "Check after extract",
        PlanStatus::Problem(_) => "Problem",
        PlanStatus::Skipped => "Not ticked",
        PlanStatus::NotInList => "Not in list",
    }
}

fn status_help(status: &PlanStatus) -> Option<&'static str> {
    match status {
        PlanStatus::CheckedDuringRun => {
            Some("The archive's CRC is not in the list, so it is extracted and identified from its XBE during the run.")
        }
        PlanStatus::Skipped => Some("This game is in the list but not ticked for processing."),
        PlanStatus::NotInList => Some("No list entry matches this image's title ID, region and version (or CRC)."),
        _ => None,
    }
}

pub fn status_color(status: &PlanStatus, dark: bool) -> Color32 {
    match status {
        PlanStatus::Ready if dark => Color32::from_rgb(64, 255, 64),
        PlanStatus::Ready => Color32::from_rgb(0, 140, 0),
        PlanStatus::CheckedDuringRun => Color32::from_rgb(80, 170, 255),
        PlanStatus::Problem(_) => Color32::from_rgb(255, 64, 64),
        PlanStatus::Skipped if dark => Color32::from_rgb(230, 210, 0),
        PlanStatus::Skipped => Color32::from_rgb(160, 140, 0),
        PlanStatus::NotInList => Color32::GRAY,
    }
}
