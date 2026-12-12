use crate::{
    audit::{self, Verification},
    folder_export::{self, FolderExportEvent, FolderExportPlan, FolderExportProgress},
    inventory::Inventory,
    scanner::{
        self, PreviewExample, ScanEvent, ScanOptions, ScanProgress, ScanSummary, SkippedRecord,
    },
    settings::{AppSettings, Appearance},
};
use crossbeam_channel::{Receiver, unbounded};
use eframe::egui::{self, Color32, RichText, Theme, ThemePreference};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub struct M7ScanApp {
    settings: AppSettings,
    inputs: Vec<PathBuf>,
    find: String,
    replace: String,
    include_folders: String,
    exclude_folders: String,
    include_extensions: String,
    exclude_extensions: String,
    summary: Option<ScanSummary>,
    preview_options: Option<ScanOptions>,
    receiver: Option<Receiver<ScanEvent>>,
    cancel: Option<Arc<AtomicBool>>,
    export_receiver: Option<Receiver<FolderExportEvent>>,
    export_cancel: Option<Arc<AtomicBool>>,
    progress: ScanProgress,
    export_progress: FolderExportProgress,
    scanning: bool,
    exporting: bool,
    preview_ready: bool,
    applied_plan: Option<FolderExportPlan>,
    last_export_path: Option<PathBuf>,
    last_recovery_path: Option<PathBuf>,
    status: String,
    inventory: Option<Inventory>,
    inventory_receiver: Option<Receiver<Result<Inventory, String>>>,
    inventory_cancel: Option<Arc<AtomicBool>>,
    excluded_paths: BTreeSet<PathBuf>,
    custom_scope: bool,
    protected_links: scanner::LinkProtection,
    skip_contents: bool,
    skip_names: bool,
    additional_rules: Vec<(String, String)>,
    verify_after_export: bool,
    verification: Option<Verification>,
    verification_receiver: Option<Receiver<Result<Verification, String>>>,
    verification_cancel: Option<Arc<AtomicBool>>,
}

impl M7ScanApp {
    pub fn new(cc: &eframe::CreationContext<'_>, settings: AppSettings) -> Self {
        apply_theme(&cc.egui_ctx, settings.appearance);
        Self {
            settings,
            inputs: Vec::new(),
            find: String::new(),
            replace: String::new(),
            include_folders: String::new(),
            exclude_folders: String::new(),
            include_extensions: String::new(),
            exclude_extensions: String::new(),
            summary: None,
            preview_options: None,
            receiver: None,
            cancel: None,
            export_receiver: None,
            export_cancel: None,
            progress: ScanProgress::default(),
            export_progress: FolderExportProgress::default(),
            scanning: false,
            exporting: false,
            preview_ready: false,
            applied_plan: None,
            last_export_path: None,
            last_recovery_path: None,
            status: "Folders ya files add karo, phir Find aur Replace bharo.".to_owned(),
            inventory: None,
            inventory_receiver: None,
            inventory_cancel: None,
            excluded_paths: BTreeSet::new(),
            custom_scope: false,
            protected_links: scanner::LinkProtection::default(),
            skip_contents: false,
            skip_names: false,
            additional_rules: Vec::new(),
            verify_after_export: true,
            verification: None,
            verification_receiver: None,
            verification_cancel: None,
        }
    }

    fn options(&self) -> ScanOptions {
        ScanOptions {
            find: self.find.clone(),
            replace: self.replace.clone(),
            case_sensitive: self.settings.case_sensitive,
            include_urls: true,
            skip_git: !self.custom_scope || self.settings.skip_git,
            respect_ignore: self.custom_scope && self.settings.respect_gitignore,
            max_file_size_mib: self.settings.max_file_size_mib,
            include_folders: self.scope_filter(&self.include_folders),
            exclude_folders: self.scope_filter(&self.exclude_folders),
            include_extensions: self.scope_filter(&self.include_extensions),
            exclude_extensions: self.scope_filter(&self.exclude_extensions),
            excluded_paths: self.excluded_paths.clone(),
            protected_links: if self.custom_scope {
                self.protected_links
            } else {
                Default::default()
            },
            skip_contents: self.custom_scope && self.skip_contents,
            skip_names: self.custom_scope && self.skip_names,
            additional_rules: self
                .additional_rules
                .iter()
                .filter(|(find, _)| !find.is_empty())
                .cloned()
                .collect(),
        }
    }

    fn scope_filter(&self, value: &str) -> Vec<String> {
        if self.custom_scope {
            scanner::parse_filter_text(value)
        } else {
            Vec::new()
        }
    }

    fn refresh_inventory(&mut self) {
        if let Some(cancel) = self.inventory_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.inventory = None;
        self.inventory_receiver = None;
        if self.inputs.is_empty() {
            return;
        }
        let inputs = self.inputs.clone();
        let (tx, rx) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        self.inventory_cancel = Some(Arc::clone(&cancel));
        self.inventory_receiver = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(Inventory::read(inputs, &cancel));
        });
    }

    fn receive_inventory(&mut self) {
        let Some(result) = self
            .inventory_receiver
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        else {
            return;
        };
        self.inventory_receiver = None;
        self.inventory_cancel = None;
        match result {
            Ok(inventory) => self.inventory = Some(inventory),
            Err(error) => self.status = error,
        }
    }

    fn clear_plan(&mut self) {
        self.preview_ready = false;
        self.applied_plan = None;
        self.last_export_path = None;
        self.verification = None;
        self.verification_receiver = None;
        if let Some(cancel) = self.verification_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    fn add_input(&mut self, path: PathBuf) {
        self.add_inputs(std::iter::once(path));
    }

    fn add_inputs(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.inputs.extend(paths);
        self.inputs.sort();
        self.inputs.dedup();
        self.refresh_inventory();
        self.clear_plan();
        self.summary = None;
        self.preview_options = None;
        self.status = format!("{} item(s) selected.", self.inputs.len());
    }

    fn add_folder(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Add a folder")
            .pick_folder()
        {
            self.add_input(path);
        }
    }

    fn add_files(&mut self) {
        if let Some(paths) = rfd::FileDialog::new().set_title("Add files").pick_files() {
            self.add_inputs(paths);
        }
    }

    fn start_preview(&mut self) {
        if self.scanning || self.exporting {
            return;
        }
        let options = self.options();
        if options.rules().next().is_none() {
            self.status = "Find box mein text likho.".to_owned();
            return;
        }
        if self.inputs.is_empty() {
            self.status = "Pehle kam se kam ek folder ya file add karo.".to_owned();
            return;
        }
        let inputs = self.inputs.clone();
        let worker_options = options.clone();
        let (sender, receiver) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        self.receiver = Some(receiver);
        self.cancel = Some(cancel);
        self.clear_plan();
        self.summary = None;
        self.preview_options = Some(options);
        self.preview_ready = false;
        self.applied_plan = None;
        self.last_export_path = None;
        self.progress = ScanProgress::default();
        self.scanning = true;
        self.status = "Poore selected folder tree mein preview chal raha hai…".to_owned();
        std::thread::spawn(move || {
            let error_sender = sender.clone();
            let result = scanner::scan_inputs(inputs, worker_options, worker_cancel, sender);
            let _ = error_sender.send(ScanEvent::Finished(result));
        });
    }

    fn receive_scan_events(&mut self) {
        let events: Vec<ScanEvent> = self
            .receiver
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for event in events {
            match event {
                ScanEvent::Progress(progress) => self.progress = progress,
                ScanEvent::Finished(result) => {
                    self.scanning = false;
                    self.cancel = None;
                    self.receiver = None;
                    match result {
                        Ok(summary) => {
                            self.preview_ready = !summary.cancelled;
                            self.status = if summary.cancelled {
                                "Preview cancelled. Partial results cannot be exported.".to_owned()
                            } else {
                                format!(
                                    "Preview ready: {} text replacements, {} path-name matches across {} eligible files.",
                                    summary.match_count,
                                    summary.path_match_count,
                                    summary.files_visited
                                )
                            };
                            self.summary = Some(summary);
                        }
                        Err(error) => {
                            self.preview_options = None;
                            self.preview_ready = false;
                            self.status = error;
                        }
                    }
                }
            }
        }
    }

    fn receive_export_events(&mut self) {
        let events: Vec<FolderExportEvent> = self
            .export_receiver
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for event in events {
            match event {
                FolderExportEvent::Progress(progress) => self.export_progress = progress,
                FolderExportEvent::Finished(result) => {
                    self.exporting = false;
                    self.export_cancel = None;
                    self.export_receiver = None;
                    match result {
                        Ok(result) => {
                            self.last_export_path = Some(result.output_path.clone());
                            self.status = if let Some(recovery) = result.recovery_path {
                                self.last_recovery_path = Some(recovery.clone());
                                self.preview_ready = false;
                                self.summary = None;
                                self.preview_options = None;
                                self.refresh_inventory();
                                format!(
                                    "Applied in {}. Only {} changed files were replaced; {} paths were renamed. Recovery folder: {}",
                                    result.output_path.display(),
                                    result.changed_files,
                                    result.renamed_paths,
                                    recovery.display()
                                )
                            } else {
                                format!(
                                    "Export ready: {} files copied ({}), {} content files changed, {} file/folder names changed, {} replacements. Folder: {}. Skipped links: {}.",
                                    result.files_copied,
                                    format_bytes(result.bytes_copied),
                                    result.changed_files,
                                    result.renamed_paths,
                                    result.match_count,
                                    result.output_path.display(),
                                    result.skipped_entries
                                )
                            };
                            if self.verify_after_export {
                                self.start_verification();
                            }
                        }
                        Err(error) => self.status = error,
                    }
                }
            }
        }
    }

    fn preview_is_stale(&self) -> bool {
        self.preview_options.as_ref() != Some(&self.options()) || self.summary.is_none()
    }

    fn apply_changes(&mut self) {
        if !self.preview_ready || self.preview_is_stale() {
            self.status =
                "Settings ya selected items badle hain. Pehle preview dobara chalao.".to_owned();
            return;
        }
        let Some(summary) = &self.summary else {
            self.status = "Pehle Preview Changes chalao.".to_owned();
            return;
        };
        match FolderExportPlan::from_summary(summary, self.options()) {
            Ok(plan) => {
                self.status = format!(
                    "{} text replacements aur {} path matches export ke liye ready hain. Source par kuch write nahi hua.",
                    plan.match_count(),
                    plan.path_match_count()
                );
                self.applied_plan = Some(plan);
                self.last_export_path = None;
            }
            Err(error) => self.status = error,
        }
    }

    fn choose_export_location(&mut self) {
        let Some(plan) = self.applied_plan.clone() else {
            self.status = "Pehle Apply Changes dabao.".to_owned();
            return;
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title(format!("Choose a parent for {}", plan.suggested_name()));
        if let Some(parent) = plan
            .inputs_for_dialog()
            .first()
            .and_then(|path| path.parent())
        {
            let initial = if plan.single_folder().is_some() {
                parent.parent().unwrap_or(parent)
            } else {
                parent
            };
            dialog = dialog.set_directory(initial);
        }
        if let Some(destination) = dialog.pick_folder() {
            self.start_export(plan, Some(destination));
        }
    }

    fn confirm_in_place(&mut self) {
        if self.preview_is_stale() || !self.preview_ready {
            return;
        }
        let Some(summary) = &self.summary else {
            return;
        };
        let plan = match FolderExportPlan::from_summary(summary, self.options()) {
            Ok(plan) => plan,
            Err(error) => {
                self.status = error;
                return;
            }
        };
        let Some(root) = plan.single_folder() else {
            self.status = "Select one source folder to apply changes in place.".to_owned();
            return;
        };
        let choice = rfd::MessageDialog::new()
            .set_title("Apply in Same Folder")
            .set_description(format!("Apply {} text replacements to {} changed files and {} path-name matches in {}? Unchanged files will not be copied or rewritten. Original versions will be kept in a sibling recovery folder.", plan.match_count(), plan.changed_file_count(), plan.path_match_count(), root.display()))
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show();
        if choice == rfd::MessageDialogResult::Ok {
            self.applied_plan = Some(plan.clone());
            self.last_export_path = None;
            self.verification = None;
            self.start_export(plan, None);
        }
    }

    fn start_export(&mut self, plan: FolderExportPlan, destination: Option<PathBuf>) {
        if self.exporting {
            return;
        }
        let (sender, receiver) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        self.export_receiver = Some(receiver);
        self.export_cancel = Some(cancel);
        self.export_progress = FolderExportProgress::default();
        self.exporting = true;
        self.status = if destination.is_some() {
            "Naya export folder ban raha hai…"
        } else {
            "Recovery files aur in-place changes prepare ho rahe hain…"
        }
        .to_owned();
        std::thread::spawn(move || match destination {
            Some(destination) => {
                folder_export::export_folder(plan, destination, worker_cancel, sender)
            }
            None => folder_export::apply_in_same_folder(plan, worker_cancel, sender),
        });
    }

    fn open_export(&mut self) {
        let Some(path) = &self.last_export_path else {
            return;
        };
        let Some(windows) = std::env::var_os("SystemRoot") else {
            self.status = "Windows folder ka path nahi mila.".to_owned();
            return;
        };
        let explorer = PathBuf::from(windows).join("explorer.exe");
        if let Err(error) = std::process::Command::new(explorer).arg(path).spawn() {
            self.status = format!("Folder open nahi hua: {error}");
        }
    }

    fn restore_last_apply(&mut self) {
        let Some(path) = self.last_recovery_path.clone() else {
            return;
        };
        let choice = rfd::MessageDialog::new()
            .set_title("Restore previous files")
            .set_description(format!(
                "Restore the original files from this recovery folder? This reverses the last Apply in Same Folder operation.\n\n{}",
                path.display()
            ))
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show();
        if choice != rfd::MessageDialogResult::Ok {
            return;
        }
        match folder_export::restore_in_same_folder(&path) {
            Ok(items) => {
                self.last_recovery_path = None;
                self.last_export_path = None;
                self.preview_ready = false;
                self.summary = None;
                self.preview_options = None;
                self.applied_plan = None;
                self.verification = None;
                self.refresh_inventory();
                self.status = format!(
                    "Original files restored. {items} recovery moves were reversed; updated files remain in the recovery folder."
                );
            }
            Err(error) => self.status = error,
        }
    }

    fn start_verification(&mut self) {
        let (Some(path), Some(plan)) = (&self.last_export_path, &self.applied_plan) else {
            return;
        };
        if self.verification_receiver.is_some() {
            return;
        }
        let path = path.clone();
        let options = plan.options().clone();
        let (tx, rx) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        self.verification_cancel = Some(Arc::clone(&cancel));
        self.verification_receiver = Some(rx);
        self.verification = None;
        std::thread::spawn(move || {
            let _ = tx.send(audit::verify(path, options, cancel));
        });
    }

    fn receive_verification(&mut self) {
        let Some(result) = self
            .verification_receiver
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        else {
            return;
        };
        self.verification_receiver = None;
        self.verification_cancel = None;
        match result {
            Ok(result) => self.verification = Some(result),
            Err(error) => self.status = error,
        }
    }

    fn save_report(&mut self) {
        let (Some(summary), Some(options)) = (&self.summary, &self.preview_options) else {
            return;
        };
        let Some(path) = rfd::FileDialog::new()
            .set_file_name("m7scan-report.json")
            .add_filter("JSON report", &["json"])
            .save_file()
        else {
            return;
        };
        self.status = match audit::save_report(&path, summary, options, self.verification.as_ref())
        {
            Ok(()) => format!("Report saved to {}", path.display()),
            Err(error) => format!("Could not save report: {error}"),
        };
    }

    fn process_drop(&mut self, ctx: &egui::Context) {
        if self.scanning || self.exporting {
            return;
        }
        let paths = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect::<Vec<_>>()
        });
        if !paths.is_empty() {
            self.add_inputs(paths);
        }
    }

    fn apply_appearance(&mut self, ctx: &egui::Context) {
        apply_theme(ctx, self.settings.appearance);
        if let Err(error) = self.settings.save() {
            self.status = format!("Theme save nahi hua: {error}");
        }
    }

    fn show_header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("M7S")
                    .size(18.0)
                    .strong()
                    .color(Color32::from_rgb(115, 120, 128)),
            );
            ui.separator();
            ui.label(RichText::new("M7Scan").size(24.0).strong());
            ui.label(RichText::new("Bulk Find & Replace").color(Color32::GRAY));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut changed = false;
                egui::ComboBox::from_id_salt("appearance")
                    .selected_text(format!("Theme: {}", self.settings.appearance.label()))
                    .width(130.0)
                    .show_ui(ui, |ui| {
                        for appearance in [Appearance::System, Appearance::Light, Appearance::Dark]
                        {
                            if ui
                                .selectable_value(
                                    &mut self.settings.appearance,
                                    appearance,
                                    appearance.label(),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                        }
                    });
                if changed {
                    let ctx = ui.ctx().clone();
                    self.apply_appearance(&ctx);
                }
            });
        });
        ui.label(
            "Folder ya files select karo, Find / Replace set karo, phir changed copy export karo.",
        );
        ui.separator();
    }

    fn show_inputs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Selected folders and files");
            if ui
                .add_enabled(
                    !self.scanning && !self.exporting,
                    egui::Button::new("Add Folder"),
                )
                .clicked()
            {
                self.add_folder();
            }
            if ui
                .add_enabled(
                    !self.scanning && !self.exporting,
                    egui::Button::new("Add Files"),
                )
                .clicked()
            {
                self.add_files();
            }
            if ui
                .add_enabled(
                    !self.inputs.is_empty() && !self.scanning && !self.exporting,
                    egui::Button::new("Clear all"),
                )
                .clicked()
            {
                self.inputs.clear();
                self.excluded_paths.clear();
                self.refresh_inventory();
                self.clear_plan();
                self.summary = None;
                self.preview_options = None;
                self.status = "Selected items clear ho gaye.".to_owned();
            }
        });
        if self.inputs.is_empty() {
            ui.label(
                RichText::new("Yahan folder ya files drag-drop bhi kar sakte ho.")
                    .color(Color32::GRAY),
            );
        } else {
            let mut remove = None;
            egui::ScrollArea::vertical()
                .max_height(116.0)
                .show(ui, |ui| {
                    for (index, path) in self.inputs.iter().enumerate() {
                        ui.horizontal(|ui| {
                            let kind = if path.is_dir() { "Folder" } else { "File" };
                            ui.label(RichText::new(kind).strong());
                            ui.add_sized(
                                [ui.available_width() - 76.0, 24.0],
                                egui::Label::new(path.display().to_string()).truncate(),
                            );
                            if ui
                                .add_enabled(
                                    !self.scanning && !self.exporting,
                                    egui::Button::new("Remove"),
                                )
                                .clicked()
                            {
                                remove = Some(index);
                            }
                        });
                    }
                });
            if let Some(index) = remove {
                let removed = self.inputs.remove(index);
                if let Ok(path) = removed.canonicalize() {
                    self.excluded_paths.retain(|item| !item.starts_with(&path));
                }
                self.refresh_inventory();
                self.clear_plan();
                self.summary = None;
                self.preview_options = None;
            }
        }
    }

    fn show_search(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new("Find").strong());
                ui.add_sized(
                    [ui.available_width(), 34.0],
                    egui::TextEdit::singleline(&mut self.find).hint_text("Text to find"),
                );
            });
        });
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new("Replace with").strong());
                ui.add_sized(
                    [ui.available_width(), 34.0],
                    egui::TextEdit::singleline(&mut self.replace).hint_text("Replacement text"),
                );
            });
        });
        let mut remove = None;
        for (index, (find, replace)) in self.additional_rules.iter_mut().enumerate() {
            ui.push_id(index, |ui| {
                ui.horizontal(|ui| {
                    let width = ((ui.available_width() - 85.0) / 2.0).max(80.0);
                    ui.add_sized(
                        [width, 28.0],
                        egui::TextEdit::singleline(find).hint_text("Find"),
                    );
                    ui.add_sized(
                        [width, 28.0],
                        egui::TextEdit::singleline(replace).hint_text("Replace with"),
                    );
                    if ui.button("Remove").clicked() {
                        remove = Some(index);
                    }
                });
            });
        }
        if let Some(index) = remove {
            self.additional_rules.remove(index);
        }
        if ui.button("Add replacement rule").clicked() {
            self.additional_rules.push(Default::default());
        }
        if !self.additional_rules.is_empty() {
            ui.weak("Rules run top to bottom. A later rule can match an earlier replacement.");
        }
    }

    fn show_scope(&mut self, ui: &mut egui::Ui) {
        ui.heading("Replace options");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.custom_scope, false, "All Modify");
            ui.selectable_value(&mut self.custom_scope, true, "Custom");
        });
        ui.checkbox(&mut self.settings.case_sensitive, "Match case");
        ui.checkbox(&mut self.verify_after_export, "Verify after export");
        if !self.custom_scope {
            ui.label(
                "Search all checked items, including links, names and supported archive text.",
            );
            ui.weak("All checked items are scanned. Unsupported binaries such as DLL/EXE files stay unchanged and appear in Skipped.");
            return;
        }
        ui.separator();
        ui.strong("Protect links from replacement");
        ui.checkbox(&mut self.protected_links.https, "HTTPS links");
        ui.checkbox(&mut self.protected_links.http, "HTTP links");
        ui.checkbox(
            &mut self.protected_links.other,
            "Other supported links and Office link targets",
        );
        ui.separator();
        ui.strong("What to skip");
        ui.checkbox(&mut self.skip_contents, "File contents");
        ui.checkbox(&mut self.skip_names, "File and folder names");
        ui.checkbox(&mut self.settings.skip_git, "Git internals");
        ui.checkbox(&mut self.settings.respect_gitignore, "Respect .gitignore");
        for (label, example, filter) in [
            ("Include folders", "src, docs/**", &mut self.include_folders),
            (
                "Exclude folders",
                "build, node_modules",
                &mut self.exclude_folders,
            ),
            (
                "Include extensions",
                ".rs, .json",
                &mut self.include_extensions,
            ),
            (
                "Exclude extensions",
                ".png, .exe",
                &mut self.exclude_extensions,
            ),
        ] {
            ui.label(label);
            ui.add(
                egui::TextEdit::singleline(filter)
                    .hint_text(example)
                    .desired_width(f32::INFINITY),
            );
        }
    }

    fn show_inventory(&mut self, ui: &mut egui::Ui) {
        if self.inventory_receiver.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Counting files and folders...");
            });
        }
        let Some(inventory) = &self.inventory else {
            return;
        };
        let mut refresh = false;
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong(format!(
                "{} files / {} folders / {} extensions",
                inventory.files,
                inventory.folders,
                inventory.extensions.len()
            ));
            if ui.button("Select all").clicked() {
                self.excluded_paths.clear();
            }
            if ui.button("Refresh").clicked() {
                refresh = true;
            }
        });
        if inventory.skipped > 0 {
            ui.weak(format!(
                "{} entries could not be listed or were filesystem links",
                inventory.skipped
            ));
        }
        egui::CollapsingHeader::new("All extensions").show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("extension inventory")
                .max_height(150.0)
                .show(ui, |ui| {
                    for (extension, count) in &inventory.extensions {
                        ui.label(format!("{extension}  /  {count}"));
                    }
                });
        });
        ui.weak("Untick an item to keep its contents and its own name unchanged in the export.");
        egui::ScrollArea::vertical()
            .id_salt("file inventory")
            .max_height(300.0)
            .show(ui, |ui| {
                inventory.show_tree(ui, &mut self.excluded_paths);
            });
        ui.weak(format!("{} explicitly unticked", self.excluded_paths.len()));
        if refresh {
            self.refresh_inventory();
        }
    }

    fn show_actions(&mut self, ui: &mut egui::Ui) {
        let stale = self.preview_is_stale();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !self.scanning
                        && !self.exporting
                        && self.inventory_receiver.is_none()
                        && !self.inputs.is_empty()
                        && (!self.find.is_empty()
                            || self
                                .additional_rules
                                .iter()
                                .any(|(find, _)| !find.is_empty())),
                    egui::Button::new("Preview Changes"),
                )
                .clicked()
            {
                self.start_preview();
            }
            if ui
                .add_enabled(
                    self.preview_ready && !stale && !self.exporting,
                    egui::Button::new("Apply Changes"),
                )
                .clicked()
            {
                self.apply_changes();
            }
            if ui
                .add_enabled(
                    self.applied_plan.is_some()
                        && !stale
                        && self.preview_ready
                        && !self.exporting
                        && self.verification_receiver.is_none(),
                    egui::Button::new("Export Folder"),
                )
                .clicked()
            {
                self.choose_export_location();
            }
            let single_folder = self.summary.as_ref().is_some_and(
                |summary| matches!(summary.inputs.as_slice(), [path] if path.is_dir()),
            );
            if ui
                .add_enabled(
                    single_folder
                        && self.preview_ready
                        && !stale
                        && !self.exporting
                        && self.verification_receiver.is_none(),
                    egui::Button::new("Apply in Same Folder"),
                )
                .clicked()
            {
                self.confirm_in_place();
            }
            if self.last_export_path.is_some() && ui.button("Open Result Folder").clicked() {
                self.open_export();
            }
            if self.last_recovery_path.is_some()
                && ui
                    .add_enabled(
                        !self.scanning && !self.exporting && self.verification_receiver.is_none(),
                        egui::Button::new("Restore Previous Files"),
                    )
                    .clicked()
            {
                self.restore_last_apply();
            }
        });
        ui.horizontal_wrapped(|ui| {
            if !stale && self.summary.is_some() && ui.button("Save JSON report").clicked() {
                self.save_report();
            }
            if self.last_export_path.is_some()
                && self.verification_receiver.is_none()
                && ui.button("Verify export").clicked()
            {
                self.start_verification();
            }
            if self.verification_receiver.is_some() {
                ui.spinner();
                ui.label("Checking the export for remaining matches...");
                if ui.button("Cancel verification").clicked()
                    && let Some(cancel) = &self.verification_cancel
                {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        });
        if let Some(result) = &self.verification {
            ui.label(format!(
                "Export verification: {} content matches, {} name matches, {} entries skipped",
                result.hits, result.name_hits, result.skipped
            ));
            if result.hits > 0 || result.name_hits > 0 {
                ui.weak("Protected items and text reintroduced by later rules can appear in this check. Save the report for paths.");
            }
        }
        if self.scanning {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "{} items seen • {} text files • {} replacements • {} read",
                    self.progress.visited,
                    self.progress.text_scanned,
                    self.progress.matches,
                    format_bytes(self.progress.bytes_read)
                ));
                if ui.button("Cancel").clicked()
                    && let Some(cancel) = &self.cancel
                {
                    cancel.store(true, Ordering::Relaxed);
                }
            });
        } else if self.exporting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "{} copied • {} changed • {} renamed • {} skipped • {} total",
                    self.export_progress.files_copied,
                    self.export_progress.changed_files,
                    self.export_progress.renamed_paths,
                    self.export_progress.skipped_entries,
                    format_bytes(self.export_progress.bytes_copied)
                ));
                if ui.button("Cancel export").clicked()
                    && let Some(cancel) = &self.export_cancel
                {
                    cancel.store(true, Ordering::Relaxed);
                }
            });
        }
    }

    fn show_preview(&self, ui: &mut egui::Ui) {
        if self.summary.is_some() && self.preview_is_stale() {
            ui.label(
                RichText::new("Inputs or filters changed. Run Preview Changes again.")
                    .color(Color32::from_rgb(186, 100, 50)),
            );
            return;
        }
        let Some(summary) = &self.summary else {
            return;
        };
        ui.separator();
        ui.heading("Preview summary");
        ui.label(format!(
            "{} files checked • {} searched • {} files with matches • {} content replacements • {} name matches • {} skipped entries",
            summary.files_visited,
            summary.text_scanned,
            summary.matched_files.len(),
            summary.match_count,
            summary.path_match_count,
            summary.skipped_count,
        ));
        if summary.skipped_count > 0 {
            ui.colored_label(
                Color32::from_rgb(186, 100, 50),
                format!(
                    "{} files were left unchanged; open Skipped examples to see why.",
                    summary.skipped_count
                ),
            );
        }
        ui.label(format!(
            "{} read • {:.1}s",
            format_bytes(summary.total_bytes),
            summary.elapsed.as_secs_f32()
        ));
        if summary.cancelled {
            ui.label("Cancelled preview cannot be applied.");
        }
        if !summary.examples.is_empty() {
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .show(ui, |ui| {
                    for example in &summary.examples {
                        show_example(ui, example);
                    }
                });
        }
        if !summary.path_match_examples.is_empty() {
            egui::CollapsingHeader::new(format!(
                "File/folder names matched ({})",
                summary.path_match_count
            ))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(120.0)
                    .show(ui, |ui| {
                        for path in &summary.path_match_examples {
                            ui.label(path);
                        }
                    });
            });
        }
        if !summary.skipped_examples.is_empty() {
            egui::CollapsingHeader::new(format!("Skipped examples ({})", summary.skipped_count))
                .default_open(summary.skipped_count > 0)
                .show(ui, |ui| {
                    show_skips(
                        ui,
                        &summary.skipped_examples[..summary.skipped_examples.len().min(100)],
                    );
                    if summary.skipped_examples.len() > 100 {
                        ui.weak("The full list is in the JSON report.");
                    }
                });
        }
    }
}

impl eframe::App for M7ScanApp {
    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root_ui.ctx().clone();
        self.receive_inventory();
        self.receive_verification();
        self.receive_scan_events();
        self.receive_export_events();
        self.process_drop(&ctx);
        egui::Panel::right("replace settings")
            .default_size(255.0)
            .resizable(true)
            .show(root_ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.show_scope(ui));
            });
        egui::CentralPanel::default().show(root_ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                self.show_header(ui);
                self.show_inputs(ui);
                self.show_inventory(ui);
                self.show_search(ui);
                ui.add_space(10.0);
                self.show_actions(ui);
                self.show_preview(ui);
                ui.separator();
                ui.label(&self.status);
                if self.applied_plan.is_some() && self.preview_ready && !self.exporting { ui.label(RichText::new("Export Folder creates a copy. Apply in Same Folder updates the source after confirmation.").small().color(Color32::GRAY)); }
            });
        });
        if self.scanning
            || self.exporting
            || self.inventory_receiver.is_some()
            || self.verification_receiver.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }
}

fn show_example(ui: &mut egui::Ui, example: &PreviewExample) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(RichText::new(&example.path).strong());
        ui.label(format!("Before: {}", example.before));
        ui.label(format!("After:  {}", example.after));
        ui.label(
            RichText::new(format!(
                "{} replacements in this example",
                example.occurrences
            ))
            .small()
            .color(Color32::GRAY),
        );
    });
}

fn show_skips(ui: &mut egui::Ui, skipped: &[SkippedRecord]) {
    egui::ScrollArea::vertical()
        .max_height(160.0)
        .show(ui, |ui| {
            for item in skipped {
                ui.label(format!("{} — {}", item.path, item.reason));
            }
        });
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn apply_theme(ctx: &egui::Context, appearance: Appearance) {
    ctx.style_mut_of(Theme::Light, |style| {
        style.visuals = egui::Visuals::light();
        style.spacing.item_spacing = egui::vec2(8.0, 7.0);
        style.spacing.button_padding = egui::vec2(11.0, 7.0);
        style.visuals.panel_fill = Color32::from_rgb(246, 247, 249);
        style.visuals.window_fill = Color32::from_rgb(252, 252, 253);
        style.visuals.extreme_bg_color = Color32::WHITE;
        style.visuals.faint_bg_color = Color32::from_rgb(239, 241, 244);
        style.visuals.selection.bg_fill = Color32::from_rgb(80, 85, 94);
    });
    ctx.style_mut_of(Theme::Dark, |style| {
        style.visuals = egui::Visuals::dark();
        style.spacing.item_spacing = egui::vec2(8.0, 7.0);
        style.spacing.button_padding = egui::vec2(11.0, 7.0);
        style.visuals.panel_fill = Color32::from_rgb(11, 11, 11);
        style.visuals.window_fill = Color32::from_rgb(15, 15, 15);
        style.visuals.extreme_bg_color = Color32::from_rgb(5, 5, 5);
        style.visuals.faint_bg_color = Color32::from_rgb(23, 23, 23);
        style.visuals.selection.bg_fill = Color32::from_rgb(75, 75, 75);
    });
    ctx.options_mut(|options| {
        options.theme_preference = match appearance {
            Appearance::System => ThemePreference::System,
            Appearance::Light => ThemePreference::Light,
            Appearance::Dark => ThemePreference::Dark,
        };
        options.fallback_theme = Theme::Light;
        options.sync_window_theme = true;
    });
}
