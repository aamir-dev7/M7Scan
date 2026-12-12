mod app;
mod audit;
mod folder_export;
mod inventory;
mod scanner;
mod settings;

#[cfg(test)]
mod regression_tests;

fn main() -> eframe::Result<()> {
    let settings = settings::AppSettings::load();
    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_app_id("MinatoDev7.M7Scan")
            .with_title("M7Scan")
            .with_inner_size([1100.0, 760.0])
            .with_min_inner_size([900.0, 620.0])
            .with_drag_and_drop(true),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };

    eframe::run_native(
        "M7Scan",
        native_options,
        Box::new(move |creation_context| {
            Ok(Box::new(app::M7ScanApp::new(creation_context, settings)))
        }),
    )
}
