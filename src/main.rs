//! TableRustin desktop app.

// No console window on Windows, also for the background service.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;

fn main() -> eframe::Result {
    tablerustin::init_tls();
    if std::env::args().any(|a| a == tablerustin::backup::service::SERVICE_ARG) {
        return run_backup_service();
    }
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("TableRustin")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([760.0, 480.0])
            .with_icon(std::sync::Arc::new(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon/icon-256.png"))
                    .expect("the bundled icon is a valid PNG"),
            )),
        ..Default::default()
    };
    eframe::run_native(
        "TableRustin",
        options,
        Box::new(|cc| Ok(Box::new(app::TableRustinApp::new(cc)))),
    )
}

/// `tablerustin --backup-service`: no window, runs scheduled backups.
fn run_backup_service() -> eframe::Result {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("could not start the async runtime");
    if let Err(e) = rt.block_on(tablerustin::backup::jobs::run_service()) {
        eprintln!(
            "TableRustin backup service: {}",
            tablerustin::db::error_text(&e)
        );
        std::process::exit(1);
    }
    Ok(())
}
