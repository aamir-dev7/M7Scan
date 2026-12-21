mod app;
mod audit;
mod brand_rules;
mod folder_export;
mod git_rebrand;
mod inventory;
mod preset;
mod scanner;
mod settings;
mod theme;

#[cfg(test)]
mod regression_tests;

fn main() -> eframe::Result<()> {
    let settings = settings::AppSettings::load();
    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_app_id("MinatoDev7.M7Scan")
            .with_title("M7Scan — Bulk Find & Replace / Repo Rebrander")
            .with_inner_size([1180.0, 800.0])
            .with_min_inner_size([920.0, 640.0])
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
