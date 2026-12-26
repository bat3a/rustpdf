#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
#[cfg(windows)]
mod notices;
mod config;
mod icons;
mod pdf_engine;
mod pdf_preview;
#[cfg(test)]
mod tests;
mod theme;
mod ui_kit;
mod viewer;
mod windows_integration;

use app::RustPdfApp;
use std::io::Write;

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let dir = config::app_data_dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(config::crash_log_path())
        {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "[{}] PANIC: {}", ts, info);
        }
        default_hook(info);
    }));
}

fn load_app_icon() -> Option<egui::IconData> {
    let bytes = include_bytes!("../assets/rustpdf.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result<()> {
    install_panic_hook();
    let cfg = config::AppConfig::load();
    let launch = windows_integration::parse_launch_args(std::env::args().skip(1));
    let cli_pdf = launch.path.filter(|p| p.is_file());
    let open_in_viewer = launch.open_in_viewer;

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([
            cfg.window_width.max(theme::MIN_WINDOW_W),
            cfg.window_height.max(theme::MIN_WINDOW_H),
        ])
        .with_min_inner_size([theme::MIN_WINDOW_W, theme::MIN_WINDOW_H])
        .with_title("RustPDF — Offline PDF Studio");
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "RustPDF",
        options,
        Box::new(move |cc| {
            let mut app = RustPdfApp::new(cc);
            if let Some(pdf_path) = cli_pdf.clone() {
                if open_in_viewer {
                    app.open_cli_pdf_in_viewer(pdf_path);
                } else {
                    app.open_cli_pdf(pdf_path);
                }
            }
            Ok(Box::new(app))
        }),
    )
}
