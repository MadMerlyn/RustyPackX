//! The main window: game list, filters and configuration.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use rustypackx_core::{
    ALL_SECTIONS, CompressOption, Config, GameData, GameDataFilter, GroupingOption, ScrubOption, gamedata,
    is_all_sections,
};

use crate::cracktro::Cracktro;
use crate::jobs::{Job, JobKind};

pub const ACCENT: Color32 = Color32::from_rgb(0x00, 0x73, 0x00);
const SPLASH: &[u8] = include_bytes!("../assets/teamresurgent.jpg");
const SPLASH_HOLD: f32 = 2.0;
const SPLASH_FADE: f32 = 1.5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortColumn {
    Process,
    TitleId,
    Version,
    Region,
    TitleName,
    Letter,
    XbeTitle,
    FolderName,
    IsoName,
    IsoChecksum,
    Info,
}

impl SortColumn {
    fn key(self, g: &GameData) -> String {
        match self {
            Self::Process => g.process.to_lowercase(),
            Self::TitleId => g.title_id.to_lowercase(),
            Self::Version => g.version.to_lowercase(),
            Self::Region => g.region.to_lowercase(),
            Self::TitleName => g.title_name.to_lowercase(),
            Self::Letter => g.letter.to_lowercase(),
            Self::XbeTitle => g.xbe_title.to_lowercase(),
            Self::FolderName => g.folder_name.to_lowercase(),
            Self::IsoName => g.iso_name.to_lowercase(),
            Self::IsoChecksum => g.iso_checksum.to_lowercase(),
            Self::Info => g.info.to_lowercase(),
        }
    }
}

struct Message {
    title: String,
    text: String,
}

pub struct RustyApp {
    games: Vec<GameData>,
    load_error: Option<String>,
    sections: Vec<String>,
    config: Config,
    saved_config: Config,
    search: String,
    show_invalid: bool,
    sort: Option<(SortColumn, bool)>,
    selected: HashSet<usize>,
    anchor: Option<usize>,
    job: Option<Job>,
    message: Option<Message>,
    about: Option<Cracktro>,
    splash: Option<(egui::TextureHandle, Instant)>,
}

impl RustyApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = &cc.egui_ctx;
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let mut visuals = theme.default_visuals();
            visuals.selection.bg_fill = ACCENT;
            visuals.selection.stroke.color = Color32::WHITE;
            visuals.hyperlink_color = Color32::from_rgb(0x40, 0xC0, 0x40);
            ctx.set_visuals_of(theme, visuals);
        }

        let config = Config::load();
        let (games, load_error) = match gamedata::load() {
            Ok(g) => (g, None),
            Err(e) => (Vec::new(), Some(format!("Unable to load RepackList.json: {e}"))),
        };
        let mut sections: Vec<String> = games.iter().map(|g| g.section.clone()).collect();
        sections.sort();
        sections.dedup();
        sections.insert(0, ALL_SECTIONS.to_string());

        let mut config = config;
        if !sections.iter().any(|s| s.eq_ignore_ascii_case(&config.section)) {
            config.section = ALL_SECTIONS.to_string();
        }

        let splash = image::load_from_memory(SPLASH).ok().map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let image = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
            (ctx.load_texture("splash", image, egui::TextureOptions::LINEAR), Instant::now())
        });

        Self {
            games,
            load_error,
            sections,
            saved_config: config.clone(),
            config,
            search: String::new(),
            show_invalid: false,
            sort: None,
            selected: HashSet::new(),
            anchor: None,
            job: None,
            message: None,
            about: None,
            splash,
        }
    }

    fn section_filter(&self) -> Option<String> {
        (!is_all_sections(&self.config.section)).then(|| self.config.section.clone())
    }

    fn is_filtered_out(&self, game: &GameData, search: &str) -> bool {
        if !game.in_section(self.section_filter().as_deref()) {
            return true;
        }
        if self.show_invalid && game.is_valid() {
            return true;
        }
        if search.is_empty() {
            return false;
        }
        match self.config.filter_type.field(game) {
            Some(field) => !field.to_lowercase().contains(search),
            None => false,
        }
    }

    /// Indices of the games shown in the grid, in display order.
    fn visible(&self) -> Vec<usize> {
        let search = self.search.to_lowercase();
        let mut rows: Vec<usize> =
            (0..self.games.len()).filter(|&i| !self.is_filtered_out(&self.games[i], &search)).collect();
        if let Some((column, ascending)) = self.sort {
            rows.sort_by_cached_key(|&i| column.key(&self.games[i]));
            if !ascending {
                rows.reverse();
            }
        }
        rows
    }

    fn message(&mut self, title: &str, text: impl Into<String>) {
        self.message = Some(Message { title: title.into(), text: text.into() });
    }

    fn save_config_if_changed(&mut self) {
        if self.config != self.saved_config {
            let _ = self.config.save();
            self.saved_config = self.config.clone();
        }
    }

    fn start_job(&mut self, kind: JobKind, ctx: &egui::Context) {
        self.job = Some(Job::start(kind, self.games.clone(), self.config.clone(), self.section_filter(), ctx.clone()));
    }

    fn export_selected(&mut self) {
        if self.selected.is_empty() {
            self.message("Export Selected", "Select one or more rows first.");
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("Save Selected")
            .set_file_name("Repackinator-Export.txt")
            .add_filter("Text", &["txt"])
            .save_file()
        else {
            return;
        };
        let pad = |s: &str, n: usize| format!("{s:<n$}");
        let mut text = [
            pad("Title ID", 8),
            pad("Title Name", 40),
            pad("Version", 8),
            pad("Region", 30),
            pad("Letter", 6),
            pad("XBE Title", 40),
            pad("Folder Name", 42),
            pad("ISO Name", 36),
            pad("ISO Checksum", 8),
        ]
        .join(" : ");
        text.push_str(if cfg!(windows) { "\r\n" } else { "\n" });
        for &i in self.visible().iter().filter(|i| self.selected.contains(i)) {
            let g = &self.games[i];
            text.push_str(
                &[
                    pad(&g.title_id, 8),
                    pad(&g.title_name, 40),
                    pad(&g.version, 8),
                    pad(&g.region, 30),
                    pad(&g.letter, 6),
                    pad(&g.xbe_title, 40),
                    pad(&g.folder_name, 42),
                    pad(&g.iso_name, 36),
                    pad(&g.iso_checksum, 8),
                ]
                .join(" : "),
            );
            text.push_str(if cfg!(windows) { "\r\n" } else { "\n" });
        }
        match std::fs::write(&path, text) {
            Ok(()) => self.message("Export Selected", "Game data selection has been saved."),
            Err(e) => self.message("Export Selected", format!("Unable to save: {e}")),
        }
    }

    fn set_process_for_visible(&mut self, mode: &str) {
        for i in self.visible() {
            let game = &mut self.games[i];
            let value = match mode {
                "Enable" => true,
                "Disable" => false,
                _ => !game.is_process(),
            };
            game.set_process(value);
        }
    }

    fn menu(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("Exit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Process Options", |ui| {
                for (label, mode) in [
                    ("Enable Process for Filtered Rows", "Enable"),
                    ("Disable Process for Filtered Rows", "Disable"),
                    ("Invert Process for Filtered Rows", "Invert"),
                ] {
                    if ui.button(label).clicked() {
                        self.set_process_for_visible(mode);
                        ui.close();
                    }
                }
            });
        });
    }

    fn filters(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("List");
            egui::ComboBox::from_id_salt("section").width(150.0).selected_text(self.config.section.clone()).show_ui(
                ui,
                |ui| {
                    for section in &self.sections {
                        ui.selectable_value(&mut self.config.section, section.clone(), section);
                    }
                },
            );
            ui.label("Search");
            egui::ComboBox::from_id_salt("filter").width(150.0).selected_text(self.config.filter_type.label()).show_ui(
                ui,
                |ui| {
                    for filter in GameDataFilter::ALL {
                        ui.selectable_value(&mut self.config.filter_type, filter, filter.label());
                    }
                },
            );
            ui.label("for");
            ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(300.0));
            ui.checkbox(&mut self.show_invalid, "Show Invalid");
        });
    }

    fn header_button(&mut self, ui: &mut egui::Ui, label: &str, column: SortColumn) {
        let arrow = match self.sort {
            Some((c, true)) if c == column => " ⏶",
            Some((c, false)) if c == column => " ⏷",
            _ => "",
        };
        if ui.add(egui::Button::new(RichText::new(format!("{label}{arrow}")).strong()).frame(false)).clicked() {
            self.sort = match self.sort {
                Some((c, true)) if c == column => Some((column, false)),
                Some((c, false)) if c == column => None,
                _ => Some((column, true)),
            };
        }
    }

    fn game_table(&mut self, ui: &mut egui::Ui) {
        let rows = self.visible();
        let text_height = egui::TextStyle::Body.resolve(ui.style()).size + 6.0;
        let warn = Color32::from_rgb(0xFF, 0x40, 0x40);
        let mut clicked: Option<(usize, egui::Modifiers)> = None;

        let headers: [(&str, SortColumn); 11] = [
            ("Process", SortColumn::Process),
            ("Title ID", SortColumn::TitleId),
            ("Version", SortColumn::Version),
            ("Region", SortColumn::Region),
            ("Title Name", SortColumn::TitleName),
            ("Letter", SortColumn::Letter),
            ("XBE Title", SortColumn::XbeTitle),
            ("Folder Name", SortColumn::FolderName),
            ("ISO Name", SortColumn::IsoName),
            ("ISO Checksum", SortColumn::IsoChecksum),
            ("Info", SortColumn::Info),
        ];

        egui::Frame::group(ui.style()).stroke(egui::Stroke::new(2.0, ACCENT)).show(ui, |ui| {
            egui::ScrollArea::horizontal().show(ui, |ui| {
                TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .sense(egui::Sense::click())
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::exact(60.0))
                    .column(Column::initial(75.0))
                    .column(Column::initial(75.0))
                    .column(Column::initial(65.0))
                    .column(Column::initial(230.0).clip(true))
                    .column(Column::initial(45.0))
                    .column(Column::initial(260.0).clip(true))
                    .column(Column::initial(260.0).clip(true))
                    .column(Column::initial(230.0).clip(true))
                    .column(Column::initial(95.0))
                    .column(Column::remainder().clip(true))
                    .min_scrolled_height(0.0)
                    .header(text_height + 4.0, |mut header| {
                        for (label, column) in headers {
                            header.col(|ui| self.header_button(ui, label, column));
                        }
                    })
                    .body(|body| {
                        body.rows(text_height, rows.len(), |mut row| {
                            let index = rows[row.index()];
                            row.set_selected(self.selected.contains(&index));
                            let game = &mut self.games[index];
                            row.col(|ui| {
                                let mut process = game.is_process();
                                if ui.checkbox(&mut process, "").changed() {
                                    game.set_process(process);
                                }
                            });
                            row.col(|ui| {
                                ui.label(&game.title_id);
                            });
                            row.col(|ui| {
                                ui.label(&game.version);
                            });
                            row.col(|ui| {
                                ui.label(&game.region);
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut game.title_name)
                                        .frame(egui::Frame::NONE)
                                        .desired_width(f32::INFINITY),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut game.letter)
                                        .frame(egui::Frame::NONE)
                                        .desired_width(f32::INFINITY),
                                );
                            });
                            let valid =
                                [game.is_valid_xbe_title(), game.is_valid_folder_name(), game.is_valid_iso_name()];
                            for (field, ok) in
                                [&mut game.xbe_title, &mut game.folder_name, &mut game.iso_name].into_iter().zip(valid)
                            {
                                row.col(|ui| {
                                    let mut edit = egui::TextEdit::singleline(field)
                                        .frame(egui::Frame::NONE)
                                        .desired_width(f32::INFINITY);
                                    if !ok {
                                        edit = edit.text_color(warn);
                                    }
                                    ui.add(edit);
                                });
                            }
                            row.col(|ui| {
                                ui.label(&game.iso_checksum);
                            });
                            row.col(|ui| {
                                if game.info.starts_with("http") {
                                    ui.hyperlink(&game.info);
                                } else {
                                    ui.label(&game.info);
                                }
                            });
                            if row.response().clicked() {
                                clicked = Some((index, ui_modifiers(&row.response())));
                            }
                        });
                    });
            });
        });

        if let Some((index, modifiers)) = clicked {
            if modifiers.shift
                && let Some(anchor) = self.anchor
            {
                let a = rows.iter().position(|&r| r == anchor);
                let b = rows.iter().position(|&r| r == index);
                if let (Some(a), Some(b)) = (a, b) {
                    if !modifiers.command {
                        self.selected.clear();
                    }
                    self.selected.extend(&rows[a.min(b)..=a.max(b)]);
                }
            } else if modifiers.command {
                if !self.selected.remove(&index) {
                    self.selected.insert(index);
                }
                self.anchor = Some(index);
            } else {
                self.selected.clear();
                self.selected.insert(index);
                self.anchor = Some(index);
            }
        }
    }

    fn folder_row(ui: &mut egui::Ui, label: &str, value: &mut String) {
        ui.label(label);
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(value).desired_width(400.0));
            if ui.button("...").clicked()
                && let Some(folder) = rfd::FileDialog::new()
                    .set_title(format!("Select {} Folder", label.split(' ').next().unwrap_or(label)))
                    .pick_folder()
            {
                *value = folder.to_string_lossy().into_owned();
            }
        });
        ui.end_row();
    }

    fn config_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(RichText::new("Config").strong());
        ui.add_space(4.0);
        egui::Frame::group(ui.style()).stroke(egui::Stroke::new(2.0, ACCENT)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                let c = &mut self.config;
                egui::Grid::new("options").num_columns(2).spacing([20.0, 8.0]).min_col_width(160.0).show(ui, |ui| {
                    ui.label("Grouping Option");
                    egui::ComboBox::from_id_salt("grouping")
                        .width(150.0)
                        .selected_text(c.grouping_option.label())
                        .show_ui(ui, |ui| {
                            for g in GroupingOption::ALL {
                                ui.selectable_value(&mut c.grouping_option, g, g.label());
                            }
                        });
                    ui.end_row();
                    ui.label("Compress Option");
                    egui::ComboBox::from_id_salt("compress")
                        .width(150.0)
                        .selected_text(c.compress_option.label())
                        .show_ui(ui, |ui| {
                            for o in CompressOption::ALL {
                                ui.selectable_value(&mut c.compress_option, o, o.label());
                            }
                        });
                    ui.end_row();
                    ui.label("Scrub Option");
                    egui::ComboBox::from_id_salt("scrub").width(150.0).selected_text(c.scrub_option.label()).show_ui(
                        ui,
                        |ui| {
                            for o in ScrubOption::ALL {
                                ui.selectable_value(&mut c.scrub_option, o, o.label());
                            }
                        },
                    );
                    ui.end_row();
                    ui.label("Use Uppercase");
                    ui.checkbox(&mut c.uppercase, "");
                    ui.end_row();
                    ui.label("Traverse Input Subdirs");
                    ui.checkbox(&mut c.recurse_input, "");
                    ui.end_row();
                    ui.label("Do Not Split ISO");
                    ui.checkbox(&mut c.no_split, "");
                    ui.end_row();
                });
                ui.add_space(30.0);
                egui::Grid::new("folders").num_columns(2).spacing([20.0, 8.0]).min_col_width(160.0).show(ui, |ui| {
                    Self::folder_row(ui, "Input Folder", &mut c.input_path);
                    Self::folder_row(ui, "Output Folder", &mut c.output_path);
                    Self::folder_row(ui, "Unpack Folder (optional)", &mut c.unpack_path);
                    Self::folder_row(ui, "Trainer Folder (optional)", &mut c.trainer_path);
                });
            });
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Save Changes").clicked() {
                match gamedata::save(&self.games) {
                    Ok(()) => self.message("Save Changes", "Game data list has been saved."),
                    Err(e) => self.message("Save Changes", format!("Unable to save game data: {e}")),
                }
            }
            if ui.button("Export Selected").clicked() {
                self.export_selected();
            }
            let ctx = ui.ctx().clone();
            if ui.button("Scan Output").clicked() {
                self.start_job(JobKind::Scan, &ctx);
            }
            if ui.button("Attach Update").clicked() {
                self.start_job(JobKind::AttachUpdate, &ctx);
            }
            if ui.button("Process").clicked() {
                self.start_job(JobKind::Process, &ctx);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(credits_text(ui))).clicked() {
                    self.about = Some(Cracktro::new(ui.ctx()));
                }
            });
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(job) = &mut self.job
            && let Some(games) = job.ui(ctx)
        {
            if let Some(updated) = games {
                for (game, new) in self.games.iter_mut().zip(updated) {
                    game.process = new.process;
                }
            }
            self.job = None;
        }

        if let Some(message) = &self.message {
            let mut close = false;
            egui::Modal::new(egui::Id::unique("message")).show(ctx, |ui| {
                ui.set_min_width(300.0);
                ui.heading(&message.title);
                ui.add_space(8.0);
                ui.label(&message.text);
                ui.add_space(12.0);
                close = ui.button("OK").clicked();
            });
            if close {
                self.message = None;
            }
        }

        if let Some(about) = &mut self.about
            && !about.ui(ctx)
        {
            self.about = None;
        }
    }

    /// Team Resurgent splash, faded out over the main window on start-up.
    fn splash(&mut self, ctx: &egui::Context) {
        let Some((texture, start)) = &self.splash else {
            return;
        };
        let t = start.elapsed().as_secs_f32();
        let alpha = if t < SPLASH_HOLD { 1.0 } else { 1.0 - ((t - SPLASH_HOLD) / SPLASH_FADE).min(1.0) };
        if alpha <= 0.0 {
            self.splash = None;
            return;
        }
        let screen = ctx.content_rect();
        let response = egui::Area::new(egui::Id::unique("splash"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, response) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                let bg = ctx.global_style().visuals.panel_fill;
                ui.painter().rect_filled(rect, 0.0, bg.gamma_multiply(alpha));
                let side = 600.0f32.min(rect.width()).min(rect.height());
                let image_rect = egui::Rect::from_center_size(rect.center(), egui::vec2(side, side));
                ui.painter().image(
                    texture.id(),
                    image_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::WHITE.gamma_multiply(alpha),
                );
                response
            })
            .inner;
        if response.clicked() {
            self.splash = None;
        }
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

/// Two-line credit for the About button: the original author, then the Rust port in Matrix green.
fn credits_text(ui: &egui::Ui) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let body = egui::TextStyle::Button.resolve(ui.style());
    job.append(
        "Originally coded by EqUiNoX - Team Resurgent
",
        0.0,
        egui::TextFormat { font_id: body.clone(), color: ui.visuals().text_color(), ..Default::default() },
    );
    let green = if ui.visuals().dark_mode { Color32::from_rgb(0, 255, 70) } else { Color32::from_rgb(0, 130, 40) };
    job.append(
        "Rust port by MadMerlyn",
        0.0,
        egui::TextFormat { font_id: egui::FontId::monospace(body.size), color: green, ..Default::default() },
    );
    job.halign = egui::Align::Center;
    job
}

fn ui_modifiers(response: &egui::Response) -> egui::Modifiers {
    response.ctx.input(|i| i.modifiers)
}

impl eframe::App for RustyApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("menu").show(ui, |ui| self.menu(ui));
        egui::Panel::bottom("config").resizable(false).show(ui, |ui| self.config_panel(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(error) = &self.load_error {
                ui.colored_label(Color32::from_rgb(0xFF, 0x40, 0x40), error);
            }
            self.filters(ui);
            ui.add_space(6.0);
            self.game_table(ui);
        });
        self.dialogs(&ctx);
        self.splash(&ctx);
        self.save_config_if_changed();
    }
}
