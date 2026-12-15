//! The image inspector: an image's parts, XBE, files, and a full read to verify it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use rustypackx_core::inspect::{self, ImageInfo, VerifyReport};
use rustypackx_core::{GameData, format_bytes};

use crate::app::{ACCENT, open_folder};

enum Load {
    Loading(Receiver<Result<ImageInfo, String>>),
    Loaded(Box<ImageInfo>),
    Failed(String),
}

enum VerifyEvent {
    Progress(f32),
    Done(Result<VerifyReport, String>),
}

struct VerifyRun {
    events: Receiver<VerifyEvent>,
    cancel: Arc<AtomicBool>,
    progress: f32,
    result: Option<Result<VerifyReport, String>>,
}

pub struct Inspector {
    pub path: PathBuf,
    load: Load,
    texture: Option<egui::TextureHandle>,
    verify: Option<VerifyRun>,
    file_filter: String,
    open: bool,
}

impl Inspector {
    pub fn new(path: PathBuf, ctx: &egui::Context) -> Self {
        let (tx, rx) = channel();
        let thread_path = path.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(inspect::inspect(&thread_path));
            ctx.request_repaint();
        });
        Self { path, load: Load::Loading(rx), texture: None, verify: None, file_filter: String::new(), open: true }
    }

    fn start_verify(&mut self, ctx: &egui::Context) {
        let (tx, events) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (thread_cancel, path, ctx) = (cancel.clone(), self.path.clone(), ctx.clone());
        std::thread::spawn(move || {
            let progress_tx = tx.clone();
            let progress_ctx = ctx.clone();
            let mut progress = move |p: f32| {
                let _ = progress_tx.send(VerifyEvent::Progress(p));
                progress_ctx.request_repaint();
            };
            let result = inspect::verify(&path, &mut progress, &thread_cancel);
            let _ = tx.send(VerifyEvent::Done(result));
            ctx.request_repaint();
        });
        self.verify = Some(VerifyRun { events, cancel, progress: 0.0, result: None });
    }

    /// Draws the window; returns false once it is closed.
    pub fn ui(&mut self, ctx: &egui::Context, games: &[GameData]) -> bool {
        if let Load::Loading(rx) = &self.load
            && let Ok(result) = rx.try_recv()
        {
            self.load = match result {
                Ok(info) => {
                    self.texture = info.title_image.as_deref().and_then(|bytes| {
                        let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        let image = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                        Some(ctx.load_texture(format!("title-{}", self.path.display()), image, Default::default()))
                    });
                    Load::Loaded(Box::new(info))
                }
                Err(e) => Load::Failed(e),
            };
        }
        if let Some(run) = &mut self.verify {
            while let Ok(event) = run.events.try_recv() {
                match event {
                    VerifyEvent::Progress(p) => run.progress = p,
                    VerifyEvent::Done(r) => run.result = Some(r),
                }
            }
        }

        let name = self.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let mut open = self.open;
        let mut verify_clicked = false;
        egui::Window::new(format!("🔍 {name}"))
            .id(egui::Id::unique(("inspector", &self.path)))
            .open(&mut open)
            .default_size([620.0, 560.0])
            .resizable(true)
            .show(ctx, |ui| match &self.load {
                Load::Loading(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Reading the image...");
                    });
                }
                Load::Failed(e) => {
                    ui.label(RichText::new(e).color(Color32::from_rgb(255, 80, 80)));
                }
                Load::Loaded(info) => {
                    verify_clicked =
                        details_ui(ui, info, self.texture.as_ref(), games, &mut self.verify, &mut self.file_filter);
                }
            });
        if verify_clicked {
            self.start_verify(ctx);
        }
        if !open && let Some(run) = &self.verify {
            run.cancel.store(true, Ordering::Relaxed);
        }
        self.open = open;
        open
    }
}

/// The matched list entry for an image's XBE.
fn list_entry<'a>(info: &ImageInfo, games: &'a [GameData]) -> Option<&'a GameData> {
    let id = info.xbe.as_ref()?;
    games.iter().find(|g| g.title_id == id.title_id && g.region == id.region && g.version == id.version)
}

/// Returns true when Verify was clicked.
fn details_ui(
    ui: &mut egui::Ui,
    info: &ImageInfo,
    texture: Option<&egui::TextureHandle>,
    games: &[GameData],
    verify: &mut Option<VerifyRun>,
    file_filter: &mut String,
) -> bool {
    let red = Color32::from_rgb(255, 80, 80);
    let green = if ui.visuals().dark_mode { Color32::from_rgb(64, 255, 64) } else { Color32::from_rgb(0, 140, 0) };
    let entry = list_entry(info, games);
    let mut verify_clicked = false;

    ui.horizontal_top(|ui| {
        if let Some(texture) = texture {
            ui.add(egui::Image::new(texture).fit_to_exact_size(egui::vec2(96.0, 96.0)));
            ui.add_space(8.0);
        }
        egui::Grid::new(("inspector-xbe", &info.path)).num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
            match &info.xbe {
                Some(x) => {
                    ui.label("XBE title");
                    if x.title.trim().is_empty() {
                        ui.label(RichText::new("(no title)").weak());
                    } else {
                        ui.strong(&x.title);
                    }
                    ui.end_row();
                    ui.label("Title ID");
                    ui.monospace(&x.title_id);
                    ui.end_row();
                    ui.label("Region / version");
                    ui.label(format!("{} / {}", x.region, x.version));
                    ui.end_row();
                }
                None => {
                    ui.label("XBE");
                    ui.label(RichText::new("Not readable").color(red));
                    ui.end_row();
                }
            }
            ui.label("In the list");
            match entry {
                Some(g) => ui.label(format!("{} ({}, list '{}')", g.title_name, g.region, g.section)),
                None => ui.label(RichText::new("No").weak()),
            };
            ui.end_row();
        });
    });
    ui.separator();

    egui::Grid::new(("inspector-layout", &info.path)).num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
        ui.label("Type");
        ui.label(info.kind);
        ui.end_row();
        ui.label(if info.slices.len() > 1 { "Parts" } else { "File" });
        ui.vertical(|ui| {
            for (path, size) in &info.slices {
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.label(name).on_hover_text(path.display().to_string());
                    ui.label(RichText::new(format_bytes(*size)).weak());
                });
            }
        });
        ui.end_row();
        ui.label("Size on disk");
        let mut size = format_bytes(info.file_bytes());
        if info.kind == "CCI" && info.image_bytes() > 0 {
            size.push_str(&format!(
                "  ({:.0}% of the {} image)",
                info.file_bytes() as f64 * 100.0 / info.image_bytes() as f64,
                format_bytes(info.image_bytes())
            ));
        }
        ui.label(size);
        ui.end_row();
        ui.label("Sectors");
        ui.label(format!("{} ({})", info.total_sectors, format_bytes(info.image_bytes())));
        ui.end_row();
        ui.label("Video partition");
        ui.label(if info.base_sector > 0 { "Yes (full dump)" } else { "No (game partition only)" });
        ui.end_row();
        ui.label("Files");
        ui.label(format!("{} files, {}", info.files.len(), format_bytes(info.content_bytes())));
        ui.end_row();
    });
    for problem in &info.problems {
        ui.label(RichText::new(format!("⚠ {problem}")).color(red));
    }
    ui.horizontal(|ui| {
        if ui.button("📂 Show in Folder").clicked()
            && let Some(parent) = info.path.parent()
        {
            open_folder(parent);
        }
    });
    ui.separator();

    // Verify
    match verify {
        None => {
            ui.horizontal(|ui| {
                verify_clicked = ui
                    .add(egui::Button::new(RichText::new("✔ Verify").strong()).fill(ACCENT))
                    .on_hover_text("Read every sector, report unreadable ones and work out the image's CRC32.")
                    .clicked();
                ui.label(RichText::new("Reads the whole image.").weak());
            });
        }
        Some(run) => match &run.result {
            None => {
                ui.horizontal(|ui| {
                    ui.add(egui::ProgressBar::new(run.progress).show_percentage().fill(ACCENT).desired_width(300.0));
                    if ui.button("Cancel").clicked() {
                        run.cancel.store(true, Ordering::Relaxed);
                    }
                });
            }
            Some(Err(e)) => {
                ui.label(RichText::new(e).color(red));
            }
            Some(Ok(report)) if report.cancelled => {
                ui.label(RichText::new("Verify cancelled.").weak());
            }
            Some(Ok(report)) => {
                if report.ok() {
                    ui.label(RichText::new(format!("✔ All {} sectors read.", report.sectors)).color(green).strong());
                } else {
                    let first: Vec<String> = report.unreadable.iter().take(10).map(u32::to_string).collect();
                    ui.label(
                        RichText::new(format!(
                            "✖ {} of {} sectors unreadable (first: {}).",
                            report.unreadable_count,
                            report.sectors,
                            first.join(", ")
                        ))
                        .color(red)
                        .strong(),
                    );
                }
                ui.horizontal(|ui| {
                    ui.label("CRC32");
                    ui.monospace(report.crc_string());
                    if ui.small_button("Copy").clicked() {
                        ui.ctx().copy_text(report.crc_string());
                    }
                    match entry.map(|g| g.iso_checksum.as_str()).filter(|c| !c.is_empty()) {
                        Some(listed) if format!("{listed:0>8}").eq_ignore_ascii_case(&report.crc_string()) => {
                            ui.label(RichText::new("matches the list: an unmodified dump").color(green));
                        }
                        Some(listed) => {
                            ui.label(
                                RichText::new(format!(
                                    "list has {listed} (expected for scrubbed, trimmed or repacked images)"
                                ))
                                .weak(),
                            );
                        }
                        None => {}
                    }
                });
            }
        },
    }
    ui.separator();

    // Files
    egui::CollapsingHeader::new(format!("Files ({})", info.files.len())).id_salt(("inspector-files", &info.path)).show(
        ui,
        |ui| {
            ui.add(egui::TextEdit::singleline(file_filter).hint_text("Filter").desired_width(240.0));
            let filter = file_filter.to_lowercase();
            let rows: Vec<&(String, u64)> =
                info.files.iter().filter(|(p, _)| filter.is_empty() || p.to_lowercase().contains(&filter)).collect();
            TableBuilder::new(ui)
                .id_salt(("inspector-file-table", &info.path))
                .striped(true)
                .column(Column::remainder().clip(true))
                .column(Column::exact(90.0))
                .max_scroll_height(260.0)
                .body(|body| {
                    body.rows(18.0, rows.len(), |mut row| {
                        let (path, size) = rows[row.index()];
                        row.col(|ui| {
                            ui.label(path);
                        });
                        row.col(|ui| {
                            ui.label(format_bytes(*size));
                        });
                    });
                });
        },
    );
    verify_clicked
}
