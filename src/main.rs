//! TableRustin desktop app.

mod app;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("TableRustin")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([760.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "TableRustin",
        options,
        Box::new(|cc| Ok(Box::new(app::TableRustinApp::new(cc)))),
    )
}
