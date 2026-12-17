mod app;
mod browse;
mod config;
mod ssh;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("laits-backup")
            .with_inner_size([900.0, 600.0]),
        ..Default::default()
    };

    eframe::run_native(
        "laits-backup",
        options,
        Box::new(|_cc| Ok(Box::new(app::BackupApp::new()))),
    )
}
