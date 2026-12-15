//! "Add to list": a new list entry for a game the pre-flight found but the list does not have.

use std::path::PathBuf;

use eframe::egui::{self, Color32, RichText};
use rustypackx_core::gamedata::{MAX_FOLDER_NAME, MAX_ISO_NAME, MAX_XBE_TITLE, suggest_entry};
use rustypackx_core::preflight::XbeIdentity;
use rustypackx_core::{GameData, utility};

use crate::app::ACCENT;

pub enum AddAction {
    None,
    Cancel,
    /// The entry, the XBE it was made from, and the image to work out its checksum from.
    Add(Box<GameData>, XbeIdentity, Option<PathBuf>),
}

pub struct AddGame {
    entry: GameData,
    identity: XbeIdentity,
    input: PathBuf,
    sections: Vec<String>,
    /// Work out the ISO checksum afterwards (only offered for .iso images).
    fill_crc: bool,
}

impl AddGame {
    pub fn new(identity: XbeIdentity, section: &str, sections: Vec<String>, input: PathBuf) -> Self {
        // Some XBEs (debug builds, homebrew) have no title: suggest names from the file instead.
        let title = if identity.title.trim().is_empty() {
            xboxkit::slices::name_from_slice(&input)
        } else {
            identity.title.clone()
        };
        let entry = suggest_entry(section, &identity.title_id, &identity.region, &identity.version, &title);
        let fill_crc = input.extension().is_some_and(|e| e.eq_ignore_ascii_case("iso"));
        Self { entry, identity, input, sections, fill_crc }
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> AddAction {
        let mut action = AddAction::None;
        let modal = egui::Modal::new(egui::Id::unique("add-game")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.heading("Add to list");
            ui.label(
                RichText::new(format!(
                    "From {}",
                    self.input.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
                ))
                .weak(),
            );
            ui.add_space(8.0);
            let e = &mut self.entry;
            let mut problems = Vec::new();
            egui::Grid::new("add-game-grid").num_columns(3).spacing([12.0, 8.0]).show(ui, |ui| {
                for (label, value) in [("Title ID", &e.title_id), ("Region", &e.region), ("Version", &e.version)] {
                    ui.label(label);
                    ui.label(RichText::new(value.as_str()).monospace());
                    ui.label("");
                    ui.end_row();
                }

                ui.label("List");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut e.section).desired_width(200.0));
                    ui.menu_button("⏷", |ui| {
                        for s in &self.sections {
                            if ui.button(s).clicked() {
                                e.section = s.clone();
                                ui.close();
                            }
                        }
                    });
                });
                ui.label("");
                ui.end_row();

                ui.label("Title Name");
                ui.add(egui::TextEdit::singleline(&mut e.title_name).desired_width(320.0));
                ui.label("");
                ui.end_row();

                ui.label("Letter");
                ui.add(egui::TextEdit::singleline(&mut e.letter).desired_width(40.0).char_limit(1));
                ui.label("");
                ui.end_row();

                for (label, value, max) in [
                    ("XBE Title", &mut e.xbe_title, MAX_XBE_TITLE),
                    ("Folder Name", &mut e.folder_name, MAX_FOLDER_NAME),
                    ("ISO Name", &mut e.iso_name, MAX_ISO_NAME),
                ] {
                    ui.label(label);
                    ui.add(egui::TextEdit::singleline(value).desired_width(320.0));
                    let count = value.chars().count();
                    let problem = if value.trim().is_empty() {
                        Some("required".to_string())
                    } else if count > max {
                        Some(format!("{count}/{max} characters"))
                    } else if !utility::validate_fatx(value) {
                        Some("has characters FATX does not allow".to_string())
                    } else {
                        None
                    };
                    match &problem {
                        Some(p) => ui.label(RichText::new(p).color(Color32::from_rgb(255, 80, 80))),
                        None => ui.label(RichText::new(format!("{count}/{max}")).weak()),
                    };
                    if let Some(p) = problem {
                        problems.push(format!("{label}: {p}"));
                    }
                    ui.end_row();
                }
            });
            if e.section.trim().is_empty() {
                problems.push("List: required".into());
            }
            if e.letter.trim().is_empty() {
                problems.push("Letter: required".into());
            }
            ui.add_space(6.0);
            if self.input.extension().is_some_and(|e| e.eq_ignore_ascii_case("iso")) {
                ui.checkbox(
                    &mut self.fill_crc,
                    "Work out its ISO checksum afterwards (reads the whole image, in the background)",
                );
            } else {
                ui.label(
                    RichText::new(
                        "The ISO checksum is left empty: a CCI's checksum would not match the original dump.",
                    )
                    .weak()
                    .small(),
                );
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let add = egui::Button::new(RichText::new("Add and tick for processing").strong()).fill(ACCENT);
                let response = ui.add_enabled(problems.is_empty(), add);
                let response =
                    if problems.is_empty() { response } else { response.on_disabled_hover_text(problems.join("\n")) };
                if response.clicked() {
                    action = AddAction::Add(
                        Box::new(self.entry.clone()),
                        self.identity.clone(),
                        self.fill_crc.then(|| self.input.clone()),
                    );
                }
                if ui.button("Cancel").clicked() {
                    action = AddAction::Cancel;
                }
            });
        });
        if modal.should_close() && matches!(action, AddAction::None) {
            action = AddAction::Cancel;
        }
        action
    }
}
