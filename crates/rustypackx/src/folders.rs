//! The folder fields: checks shown as you type, and recently used folders.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use rustypackx_core::Config;

const RECENT_MAX: usize = 8;
const RECHECK: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Input,
    Output,
    Unpack,
    Trainer,
}

impl Slot {
    pub const ALL: [Self; 4] = [Self::Input, Self::Output, Self::Unpack, Self::Trainer];

    fn key(self) -> &'static str {
        match self {
            Self::Input => "recent_input",
            Self::Output => "recent_output",
            Self::Unpack => "recent_unpack",
            Self::Trainer => "recent_trainer",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Input => "Input Folder",
            Self::Output => "Output Folder",
            Self::Unpack => "Unpack Folder (optional)",
            Self::Trainer => "Trainer Folder (optional)",
        }
    }

    pub fn value(self, config: &mut Config) -> &mut String {
        match self {
            Self::Input => &mut config.input_path,
            Self::Output => &mut config.output_path,
            Self::Unpack => &mut config.unpack_path,
            Self::Trainer => &mut config.trainer_path,
        }
    }
}

/// A note about a folder field: an error stops Process, a hint does not.
pub enum Note {
    Error(String),
    Hint(String),
}

#[derive(Default)]
pub struct Folders {
    exists: HashMap<String, (Instant, bool)>,
    recent: HashMap<&'static str, Vec<String>>,
}

impl Folders {
    pub fn load(storage: Option<&dyn eframe::Storage>) -> Self {
        let mut folders = Self::default();
        if let Some(storage) = storage {
            for slot in Slot::ALL {
                let list = storage.get_string(slot.key()).unwrap_or_default();
                folders.recent.insert(slot.key(), list.lines().filter(|l| !l.is_empty()).map(String::from).collect());
            }
        }
        folders
    }

    pub fn save(&self, storage: &mut dyn eframe::Storage) {
        for slot in Slot::ALL {
            storage.set_string(slot.key(), self.recent.get(slot.key()).cloned().unwrap_or_default().join("\n"));
        }
    }

    /// Records the folders a run used.
    pub fn remember(&mut self, config: &Config) {
        let mut config = config.clone();
        for slot in Slot::ALL {
            let value = slot.value(&mut config).trim().to_string();
            if value.is_empty() {
                continue;
            }
            let list = self.recent.entry(slot.key()).or_default();
            list.retain(|v| !v.eq_ignore_ascii_case(&value));
            list.insert(0, value);
            list.truncate(RECENT_MAX);
        }
    }

    fn is_dir(&mut self, path: &str) -> bool {
        let now = Instant::now();
        match self.exists.get(path) {
            Some(&(at, exists)) if now.duration_since(at) < RECHECK => exists,
            _ => {
                let exists = Path::new(path).is_dir();
                self.exists.insert(path.to_string(), (now, exists));
                exists
            }
        }
    }

    pub fn note(&mut self, slot: Slot, config: &Config) -> Option<Note> {
        let same = |a: &str, b: &str| {
            !a.is_empty()
                && !b.is_empty()
                && a.trim_end_matches(['/', '\\']).eq_ignore_ascii_case(b.trim_end_matches(['/', '\\']))
        };
        let value = match slot {
            Slot::Input => &config.input_path,
            Slot::Output => &config.output_path,
            Slot::Unpack => &config.unpack_path,
            Slot::Trainer => &config.trainer_path,
        };
        if value.trim().is_empty() {
            return match slot {
                Slot::Input => Some(Note::Hint("Choose your images folder, or drop one on the window.".into())),
                Slot::Output => Some(Note::Hint("Choose where processed games go.".into())),
                _ => None,
            };
        }
        if !self.is_dir(value) {
            return Some(Note::Error("Folder does not exist.".into()));
        }
        match slot {
            Slot::Input if same(value, &config.output_path) => Some(Note::Error("Same as the Output folder.".into())),
            Slot::Unpack if same(value, &config.input_path) || same(value, &config.output_path) => {
                Some(Note::Error("Must differ from the Input and Output folders.".into()))
            }
            Slot::Output if config.recurse_input && is_inside(value, &config.input_path) => Some(Note::Hint(
                "Inside the Input folder: with Traverse Input Subdirs on, the output is read back as input.".into(),
            )),
            _ => None,
        }
    }

    /// One row of the folders grid: label, field, browse and recent buttons, and any note.
    /// `compact`: show notes as an icon with a tooltip, for narrow windows.
    pub fn row(&mut self, ui: &mut egui::Ui, slot: Slot, config: &mut Config, compact: bool) {
        let note = self.note(slot, config);
        let recent = self.recent.get(slot.key()).cloned().unwrap_or_default();
        let value = slot.value(config);
        ui.label(slot.label());
        ui.horizontal(|ui| {
            let mut edit = egui::TextEdit::singleline(value).desired_width(if compact { 260.0 } else { 400.0 });
            if let Some(Note::Error(_)) = &note {
                edit = edit.background_color(Color32::from_rgba_unmultiplied(255, 64, 64, 40));
            }
            let response = ui.add(edit);
            if let Some(Note::Error(_)) = &note {
                ui.painter().rect_stroke(
                    response.rect,
                    2.0,
                    egui::Stroke::new(1.5, Color32::from_rgb(255, 64, 64)),
                    egui::StrokeKind::Inside,
                );
            }
            if ui.button("...").on_hover_text("Browse").clicked()
                && let Some(folder) = rfd::FileDialog::new().pick_folder()
            {
                *value = folder.display().to_string();
            }
            ui.add_enabled_ui(!recent.is_empty(), |ui| {
                ui.menu_button("⏷", |ui| {
                    for folder in &recent {
                        if ui.button(folder).clicked() {
                            *value = folder.clone();
                            ui.close();
                        }
                    }
                })
                .response
                .on_hover_text("Recent folders");
            });
            match note {
                Some(Note::Error(text)) if compact => {
                    ui.label(RichText::new("⚠").color(Color32::from_rgb(255, 80, 80))).on_hover_text(text);
                }
                Some(Note::Error(text)) => {
                    ui.label(RichText::new(format!("⚠ {text}")).color(Color32::from_rgb(255, 80, 80)));
                }
                Some(Note::Hint(text)) if compact => {
                    ui.label(RichText::new("ℹ").weak()).on_hover_text(text);
                }
                Some(Note::Hint(text)) => {
                    ui.label(RichText::new(text).weak().italics());
                }
                None => {}
            }
        });
        ui.end_row();
    }
}

fn is_inside(path: &str, folder: &str) -> bool {
    !folder.is_empty() && rustypackx_core::repacker::inside(Path::new(path), Path::new(folder))
}
