#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod error;
mod export;
mod printer;
mod processing;
mod scanner;
mod settings;
mod ui;

use crate::ui::ScanAndPrintApp;

fn main() -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Scan & Print")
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
        "Scan & Print",
        native_options,
        Box::new(|cc| Ok(Box::new(ScanAndPrintApp::new(cc)))),
    )
}
