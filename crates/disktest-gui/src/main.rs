#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod dialogs;
mod ui_main;

use app::DiskTestApp;
use egui::ViewportBuilder;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("DiskTest")
            .with_inner_size([1180.0, 820.0])
            .with_min_inner_size([900.0, 650.0]),
        ..Default::default()
    };

    eframe::run_native(
        "DiskTest",
        options,
        Box::new(|cc| Ok(Box::new(DiskTestApp::new(cc)))),
    )
}
