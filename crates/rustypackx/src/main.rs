//! RustyPackX desktop app: a Rust/egui reimplementation of the Repackinator UI.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod addgame;
mod app;
mod cracktro;
mod folders;
mod history;
mod inspector;
mod jobs;
mod matrix;
mod plan;
mod search;
mod taskbar;

use eframe::egui;

const ICON: &[u8] = include_bytes!("../assets/repackinator.ico");

fn icon() -> Option<egui::IconData> {
    let image = image::load_from_memory_with_format(ICON, image::ImageFormat::Ico).ok()?.to_rgba8();
    let (width, height) = image.dimensions();
    Some(egui::IconData { rgba: image.into_raw(), width, height })
}

fn main() -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("RustyPackX V{}", rustypackx_core::VERSION))
        .with_inner_size([1280.0, 720.0])
        .with_min_inner_size([800.0, 500.0]);
    if let Some(icon) = icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("RustyPackX", options, Box::new(|cc| Ok(Box::new(app::RustyApp::new(cc)))))
}
