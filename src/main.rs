#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod apps_view;
mod cleanup_view;
mod fonts;
mod removal_ui;
mod startup;
mod titlebar;
mod tree_view;
mod treemap_view;

use eframe::egui;
use startup::Renderer;

fn main() {
    startup::install_panic_log();
    let renderer = Renderer::from_env();
    let result = std::panic::catch_unwind(|| run(renderer)).unwrap_or_else(|p| Err(startup::panic_text(&p)));
    if let Err(e) = result {
        startup::failed(renderer, &e);
    }
}

fn run(renderer: Renderer) -> Result<(), String> {
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustyDrive")
            .with_inner_size([1440.0, 880.0])
            .with_min_inner_size([960.0, 560.0])
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("bundled icon is a valid png")),
        ..Default::default()
    };
    renderer.configure(&mut options);
    eframe::run_native("RustyDrive", options, Box::new(|cc| Ok(Box::new(app::App::new(cc))))).map_err(|e| e.to_string())
}
