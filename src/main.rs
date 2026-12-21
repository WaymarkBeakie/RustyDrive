#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod apps_view;
mod cleanup_view;
mod fonts;
mod removal_ui;
mod titlebar;
mod tree_view;
mod treemap_view;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustyDrive")
            .with_inner_size([1440.0, 880.0])
            .with_min_inner_size([960.0, 560.0])
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("bundled icon is a valid png")),
        ..Default::default()
    };
    eframe::run_native("RustyDrive", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}
