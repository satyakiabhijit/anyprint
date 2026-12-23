#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod error;
mod export;
mod import;
mod printer;
mod processing;
mod scanner;
mod settings;
mod ui;
mod updater;

use crate::import::is_supported_import_file;
use crate::ui::AnyPrintApp;
use std::path::PathBuf;

fn main() -> eframe::Result<()> {
    let startup_paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|p| p.is_file() && is_supported_import_file(p))
        .collect();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("AnyPrint")
        .with_inner_size([1180.0, 790.0])
        .with_min_inner_size([920.0, 680.0]);

    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "AnyPrint",
        native_options,
        Box::new(move |cc| Ok(Box::new(AnyPrintApp::new(cc, startup_paths)))),
    )
}
