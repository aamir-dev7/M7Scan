use crate::{
    audit::{self, Verification},
    brand_rules,
    folder_export::{self, FolderExportEvent, FolderExportPlan, FolderExportProgress},
    git_rebrand::{self, GitConfig, GitInfo, GitMode, GitRebrandOutcome},
    inventory::Inventory,
    preset::{self, RebrandPreset},
    scanner::{self, ScanEvent, ScanOptions, ScanProgress, ScanSummary, SkipCategory},
    settings::{AppSettings, Appearance},
    theme,
};
use crossbeam_channel::{Receiver, unbounded};
use eframe::egui::{self, RichText};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResultTab {
    Diffs,
    Paths,
    Skipped,
    Leftovers,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StatusTone {
    Neutral,
    Success,
    Warning,
    Error,
}

struct ReportSnapshot {
    summary: ScanSummary,
    options: ScanOptions,
    git_outcome: Option<GitRebrandOutcome>,
}

pub struct M7ScanApp {
    settings: AppSettings,
    inputs: Vec<PathBuf>,
    find: String,
    replace: String,
    auto_expand_variants: bool,
    disabled_variants: BTreeSet<String>,
    additional_rules: Vec<(String, String)>,
    include_folders: String,
    exclude_folders: String,
    include_extensions: String,
    exclude_extensions: String,
    custom_scope: bool,
    protected_links: scanner::LinkProtection,
    skip_contents: bool,
    skip_names: bool,
    verify_after_export: bool,
    git_config: GitConfig,
    git_info: Option<GitInfo>,
    git_info_receiver: Option<Receiver<GitInfo>>,

    inventory: Option<Inventory>,
    inventory_receiver: Option<Receiver<Result<Inventory, String>>>,
    inventory_cancel: Option<Arc<AtomicBool>>,
    inventory_filter: String,
    excluded_paths: BTreeSet<PathBuf>,

    summary: Option<ScanSummary>,
    preview_options: Option<ScanOptions>,
    report_snapshot: Option<ReportSnapshot>,
    receiver: Option<Receiver<ScanEvent>>,
    cancel: Option<Arc<AtomicBool>>,
    export_receiver: Option<Receiver<FolderExportEvent>>,
    export_cancel: Option<Arc<AtomicBool>>,
    progress: ScanProgress,
    export_progress: FolderExportProgress,
    scanning: bool,
    exporting: bool,
    preview_ready: bool,
    last_export_path: Option<PathBuf>,
    last_git_outcome: Option<GitRebrandOutcome>,
    verification: Option<Verification>,
    verification_receiver: Option<Receiver<Result<Verification, String>>>,
    verification_cancel: Option<Arc<AtomicBool>>,
    last_applied_options: Option<ScanOptions>,

    active_tab: ResultTab,
    diff_filter: String,
    skip_filter: String,
    skip_category_filter: Option<SkipCategory>,
    skip_only_flagged: bool,
    leftover_filter: String,
    status: String,
    status_tone: StatusTone,
}

impl M7ScanApp {
    pub fn new(cc: &eframe::CreationContext<'_>, settings: AppSettings) -> Self {
        theme::apply_theme(&cc.egui_ctx, settings.appearance);
        Self {
            settings,
            inputs: Vec::new(),
            find: String::new(),
            replace: String::new(),
            auto_expand_variants: false,
            disabled_variants: BTreeSet::new(),
            additional_rules: Vec::new(),
            include_folders: String::new(),
            exclude_folders: String::new(),
            include_extensions: String::new(),
            exclude_extensions: String::new(),
            custom_scope: false,
            protected_links: scanner::LinkProtection::default(),
            skip_contents: false,
            skip_names: false,
            verify_after_export: true,
            git_config: GitConfig::default(),
            git_info: None,
            git_info_receiver: None,
            inventory: None,
            inventory_receiver: None,
            inventory_cancel: None,
            inventory_filter: String::new(),
            excluded_paths: BTreeSet::new(),
            summary: None,
            preview_options: None,
            report_snapshot: None,
            receiver: None,
            cancel: None,
            export_receiver: None,
            export_cancel: None,
            progress: ScanProgress::default(),
            export_progress: FolderExportProgress::default(),
            scanning: false,
            exporting: false,
            preview_ready: false,
            last_export_path: None,
            last_git_outcome: None,
            verification: None,
            verification_receiver: None,
            verification_cancel: None,
            last_applied_options: None,
            active_tab: ResultTab::Diffs,
            diff_filter: String::new(),
            skip_filter: String::new(),
            skip_category_filter: None,
            skip_only_flagged: false,
            leftover_filter: String::new(),
            status:
                "Add a project folder or files, enter your brand names, then run Preview Changes."
                    .to_owned(),
            status_tone: StatusTone::Neutral,
        }
    }

    fn set_status(&mut self, msg: impl Into<String>, tone: StatusTone) {
        self.status = msg.into();
        self.status_tone = tone;
    }

    fn persist_settings(&mut self) {
        if let Err(error) = self.settings.save() {
            self.set_status(
                format!("Could not save settings: {error}"),
                StatusTone::Warning,
            );
        }
    }

    fn effective_rules(&self) -> (String, String, Vec<(String, String)>) {
        let mut pairs: Vec<(String, String)> = Vec::new();
        if self.auto_expand_variants && !self.find.is_empty() {
            for variant in brand_rules::expand_brand_variants(&self.find, &self.replace) {
                if !self.disabled_variants.contains(variant.kind.key()) {
                    pairs.push((variant.find, variant.replace));
                }
            }
        } else if !self.find.is_empty() {
            pairs.push((self.find.clone(), self.replace.clone()));
        }
        for (f, r) in &self.additional_rules {
            if !f.is_empty() {
                pairs.push((f.clone(), r.clone()));
            }
        }
        if let Some((first_f, first_r)) = pairs.first().cloned() {
            (first_f, first_r, pairs.into_iter().skip(1).collect())
        } else {
            (String::new(), String::new(), Vec::new())
        }
    }

    fn options(&self) -> ScanOptions {
        let (find, replace, additional_rules) = self.effective_rules();
        ScanOptions {
            find,
            replace,
            case_sensitive: self.settings.case_sensitive,
            preserve_case: self.settings.preserve_case,
            whole_word: self.settings.whole_word,
            include_urls: true,
            skip_git: self.git_config.mode != GitMode::LeaveUntouched
                || !self.custom_scope
                || self.settings.skip_git,
            respect_ignore: self.custom_scope && self.settings.respect_gitignore,
            protect_license_files: self.settings.protect_license_files,
            detect_binary_leftovers: self.settings.detect_binary_leftovers,
            max_file_size_mib: self.settings.max_file_size_mib.clamp(1, 512),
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
            additional_rules,
        }
    }

    fn scope_filter(&self, value: &str) -> Vec<String> {
        if self.custom_scope {
            scanner::parse_filter_text(value)
        } else {
            Vec::new()
        }
    }

    fn has_any_rule(&self) -> bool {
        let (find, _, extra) = self.effective_rules();
        !find.is_empty() || !extra.is_empty()
    }

    fn single_folder_input(&self) -> Option<PathBuf> {
        if self.inputs.len() == 1 && self.inputs[0].is_dir() {
            Some(self.inputs[0].clone())
        } else {
            None
        }
    }

    fn refresh_inventory(&mut self) {
        if let Some(cancel) = self.inventory_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.inventory = None;
        self.inventory_receiver = None;
        self.git_info = None;
        self.git_info_receiver = None;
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

        if let Some(root) = self.single_folder_input() {
            let (gtx, grx) = unbounded();
            self.git_info_receiver = Some(grx);
            std::thread::spawn(move || {
                let _ = gtx.send(git_rebrand::detect_git(&root));
            });
        }
    }

    fn receive_background(&mut self) {
        if let Some(result) = self
            .inventory_receiver
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.inventory_receiver = None;
            self.inventory_cancel = None;
            match result {
                Ok(inventory) => self.inventory = Some(inventory),
                Err(error) => self.set_status(error, StatusTone::Error),
            }
        }

        if let Some(info) = self
            .git_info_receiver
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.git_info_receiver = None;
            self.git_info = Some(info);
        }

        if let Some(result) = self
            .verification_receiver
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.verification_receiver = None;
            self.verification_cancel = None;
            match result {
                Ok(result) => {
                    let total = result.total_leftovers();
                    if total == 0 {
                        self.set_status(
                            "Verification complete: 0 leftovers found across files, names, binaries, and Git.",
                            StatusTone::Success,
                        );
                    } else {
                        self.set_status(
                            format!(
                                "Verification complete: {total} leftover item(s) need attention. Open the Leftover Audit tab."
                            ),
                            StatusTone::Warning,
                        );
                    }
                    self.verification = Some(result);
                    self.active_tab = ResultTab::Leftovers;
                }
                Err(error) => self.set_status(error, StatusTone::Error),
            }
        }

        let scan_events: Vec<ScanEvent> = self
            .receiver
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for event in scan_events {
            match event {
                ScanEvent::Progress(progress) => self.progress = progress,
                ScanEvent::Finished(result) => {
                    self.scanning = false;
                    self.cancel = None;
                    self.receiver = None;
                    match result {
                        Ok(summary) => {
                            self.preview_ready = !summary.cancelled;
                            if summary.cancelled {
                                self.set_status(
                                    "Preview cancelled. Partial results cannot be exported.",
                                    StatusTone::Warning,
                                );
                            } else {
                                let bin_alerts = summary
                                    .skipped_examples
                                    .iter()
                                    .filter(|s| s.contains_find_term)
                                    .count();
                                self.set_status(
                                    format!(
                                        "Preview ready: {} replacements across {} files, {} path renames, {} skipped ({} binary alerts).",
                                        summary.match_count,
                                        summary.matched_files.len(),
                                        summary.path_match_count,
                                        summary.skipped_count,
                                        bin_alerts
                                    ),
                                    StatusTone::Success,
                                );
                                self.active_tab = if !summary.examples.is_empty() {
                                    ResultTab::Diffs
                                } else if !summary.path_match_examples.is_empty() {
                                    ResultTab::Paths
                                } else {
                                    ResultTab::Skipped
                                };
                            }
                            self.summary = Some(summary);
                        }
                        Err(error) => {
                            self.preview_options = None;
                            self.preview_ready = false;
                            self.set_status(error, StatusTone::Error);
                        }
                    }
                }
            }
        }

        let export_events: Vec<FolderExportEvent> = self
            .export_receiver
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for event in export_events {
            match event {
                FolderExportEvent::Progress(progress) => self.export_progress = progress,
                FolderExportEvent::Finished(result) => {
                    self.exporting = false;
                    self.export_cancel = None;
                    self.export_receiver = None;
                    match result {
                        Ok(result) => {
                            self.last_export_path = Some(result.output_path.clone());
                            self.last_git_outcome = result.git_outcome.clone();
                            if let (Some(summary), Some(options)) =
                                (&self.summary, &self.preview_options)
                            {
                                self.report_snapshot = Some(ReportSnapshot {
                                    summary: summary.clone(),
                                    options: options.clone(),
                                    git_outcome: result.git_outcome.clone(),
                                });
                            }
                            let git_note = result
                                .git_outcome
                                .as_ref()
                                .map(|g| format!(" {}", g.summary))
                                .unwrap_or_default();
                            if let Some(recovery) = result.recovery_path {
                                self.settings.last_recovery_path = Some(recovery.clone());
                                self.persist_settings();
                                self.preview_ready = false;
                                self.summary = None;
                                self.preview_options = None;
                                self.refresh_inventory();
                                self.set_status(
                                    format!(
                                        "Applied in {}: {} file(s) updated, {} path(s) renamed.{git_note} Recovery saved at {}",
                                        result.output_path.display(),
                                        result.changed_files,
                                        result.renamed_paths,
                                        recovery.display()
                                    ),
                                    StatusTone::Success,
                                );
                            } else {
                                self.set_status(
                                    format!(
                                        "Export complete: {} copied ({}), {} changed, {} renamed, {} replacement(s), {} skipped.{git_note} Output: {}",
                                        result.files_copied,
                                        format_bytes(result.bytes_copied),
                                        result.changed_files,
                                        result.renamed_paths,
                                        result.match_count,
                                        result.skipped_entries,
                                        result.output_path.display()
                                    ),
                                    StatusTone::Success,
                                );
                            }
                            if self.verify_after_export {
                                self.start_verification();
                            }
                        }
                        Err(error) => self.set_status(error, StatusTone::Error),
                    }
                }
            }
        }
    }

    fn clear_plan(&mut self) {
        self.preview_ready = false;
        self.last_export_path = None;
        self.last_git_outcome = None;
        self.verification = None;
        self.verification_receiver = None;
        if let Some(cancel) = self.verification_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    fn add_inputs(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.inputs.extend(paths);
        self.inputs.sort();
        self.inputs.dedup();
        self.refresh_inventory();
        self.clear_plan();
        self.summary = None;
        self.preview_options = None;
        self.set_status(
            format!("{} item(s) selected.", self.inputs.len()),
            StatusTone::Neutral,
        );
    }

    fn add_folder(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Add project folder")
            .pick_folder()
        {
            self.add_inputs(std::iter::once(path));
        }
    }

    fn add_files(&mut self) {
        if let Some(paths) = rfd::FileDialog::new().set_title("Add files").pick_files() {
            self.add_inputs(paths);
        }
    }

    fn preview_is_stale(&self) -> bool {
        self.preview_options.as_ref() != Some(&self.options()) || self.summary.is_none()
    }

    fn start_preview(&mut self) {
        if self.scanning || self.exporting {
            return;
        }
        let options = self.options();
        if options.rules().next().is_none() {
            self.set_status("Enter text in the Find box first.", StatusTone::Warning);
            return;
        }
        if self.inputs.is_empty() {
            self.set_status(
                "Add at least one folder or file first.",
                StatusTone::Warning,
            );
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
        self.progress = ScanProgress::default();
        self.scanning = true;
        self.set_status(
            "Scanning selected items for preview...",
            StatusTone::Neutral,
        );
        std::thread::spawn(move || {
            let error_sender = sender.clone();
            let result = scanner::scan_inputs(inputs, worker_options, worker_cancel, sender);
            let _ = error_sender.send(ScanEvent::Finished(result));
        });
    }

    fn build_plan(&mut self) -> Option<FolderExportPlan> {
        if !self.preview_ready || self.preview_is_stale() {
            self.set_status(
                "Inputs or settings changed. Run Preview Changes again first.",
                StatusTone::Warning,
            );
            return None;
        }
        let summary = self.summary.as_ref()?;
        match FolderExportPlan::from_summary_with_git(
            summary,
            self.options(),
            self.git_config.clone(),
        ) {
            Ok(plan) => Some(plan),
            Err(error) => {
                self.set_status(error, StatusTone::Error);
                None
            }
        }
    }

    fn export_copy(&mut self) {
        let Some(plan) = self.build_plan() else {
            return;
        };
        let mut dialog = rfd::FileDialog::new().set_title(format!(
            "Choose parent folder for {}",
            plan.suggested_name()
        ));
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
            self.last_applied_options = Some(plan.options().clone());
            self.start_export(plan, Some(destination));
        }
    }

    fn confirm_in_place(&mut self) {
        let Some(plan) = self.build_plan() else {
            return;
        };
        let Some(root) = plan.single_folder() else {
            self.set_status(
                "Apply in Same Folder requires a single selected source folder.",
                StatusTone::Warning,
            );
            return;
        };
        let git_desc = match plan.git_config().mode {
            GitMode::LeaveUntouched => "Git: leave untouched.".to_owned(),
            GitMode::FreshInit => {
                "Git: backup old .git and initialize a fresh repository with initial commit."
                    .to_owned()
            }
            GitMode::RewriteHistory => {
                "Git: backup old .git and rewrite commit messages, authors, branches, tags, and remotes."
                    .to_owned()
            }
        };
        let choice = rfd::MessageDialog::new()
            .set_title("Apply in Same Folder")
            .set_description(format!(
                "Apply {} text replacements to {} files and {} path renames in:\n{}\n\n{git_desc}\n\nOriginals will be saved in a sibling .m7scan-recovery-* folder so you can restore anytime.",
                plan.match_count(),
                plan.changed_file_count(),
                plan.path_match_count(),
                root.display()
            ))
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show();
        if choice == rfd::MessageDialogResult::Ok {
            self.last_applied_options = Some(plan.options().clone());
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
        self.set_status(
            if destination.is_some() {
                "Exporting rebranded copy..."
            } else {
                "Applying in-place changes with recovery backup..."
            },
            StatusTone::Neutral,
        );
        std::thread::spawn(move || match destination {
            Some(destination) => {
                folder_export::export_folder(plan, destination, worker_cancel, sender)
            }
            None => folder_export::apply_in_same_folder(plan, worker_cancel, sender),
        });
    }

    fn start_verification(&mut self) {
        let Some(path) = self.last_export_path.clone() else {
            return;
        };
        let Some(options) = self
            .last_applied_options
            .clone()
            .or_else(|| self.preview_options.clone())
        else {
            return;
        };
        if self.verification_receiver.is_some() {
            return;
        }
        let (tx, rx) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        self.verification_cancel = Some(Arc::clone(&cancel));
        self.verification_receiver = Some(rx);
        self.verification = None;
        std::thread::spawn(move || {
            let _ = tx.send(audit::verify(path, options, cancel));
        });
    }

    fn open_in_explorer(&mut self, path: &Path) {
        let Some(windows) = std::env::var_os("SystemRoot") else {
            self.set_status("Windows folder path is unavailable.", StatusTone::Error);
            return;
        };
        let explorer = PathBuf::from(windows).join("explorer.exe");
        let target = if path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        if let Err(error) = std::process::Command::new(explorer).arg(target).spawn() {
            self.set_status(format!("Could not open folder: {error}"), StatusTone::Error);
        }
    }

    fn restore_recovery_path(&mut self, path: PathBuf) {
        let choice = rfd::MessageDialog::new()
            .set_title("Restore Previous Files")
            .set_description(format!(
                "Restore original files (and original .git if backed up) from this recovery folder?\n\n{}",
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
                if self.settings.last_recovery_path.as_ref() == Some(&path) {
                    self.settings.last_recovery_path = None;
                    self.persist_settings();
                }
                self.last_export_path = None;
                self.preview_ready = false;
                self.summary = None;
                self.preview_options = None;
                self.verification = None;
                self.refresh_inventory();
                self.set_status(
                    format!(
                        "Original files restored ({items} move(s) reversed). Rebranded files remain inside the recovery folder."
                    ),
                    StatusTone::Success,
                );
            }
            Err(error) => self.set_status(error, StatusTone::Error),
        }
    }

    fn pick_and_restore_recovery(&mut self) {
        if let Some(folder) = rfd::FileDialog::new()
            .set_title("Select an .m7scan-recovery-* folder")
            .pick_folder()
        {
            self.restore_recovery_path(folder);
        }
    }

    fn save_report(&mut self) {
        let (summary, options, git_outcome) = if let Some(snap) = &self.report_snapshot {
            (&snap.summary, &snap.options, snap.git_outcome.as_ref())
        } else if let (Some(summary), Some(options)) = (&self.summary, &self.preview_options) {
            (summary, options, self.last_git_outcome.as_ref())
        } else {
            return;
        };
        let Some(path) = rfd::FileDialog::new()
            .set_file_name("m7scan-report.json")
            .add_filter("JSON report", &["json"])
            .save_file()
        else {
            return;
        };
        match audit::save_report_with_git(
            &path,
            summary,
            options,
            self.verification.as_ref(),
            git_outcome,
        ) {
            Ok(()) => self.set_status(
                format!("Report saved to {}", path.display()),
                StatusTone::Success,
            ),
            Err(error) => {
                self.set_status(format!("Could not save report: {error}"), StatusTone::Error)
            }
        }
    }

    fn save_preset_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_file_name("rebrand.m7scan-preset.json")
            .add_filter("M7Scan Preset", &["json"])
            .save_file()
        else {
            return;
        };
        let p = RebrandPreset {
            version: 1,
            find: self.find.clone(),
            replace: self.replace.clone(),
            case_sensitive: self.settings.case_sensitive,
            preserve_case: self.settings.preserve_case,
            whole_word: self.settings.whole_word,
            auto_expand_variants: self.auto_expand_variants,
            disabled_variants: self.disabled_variants.clone(),
            additional_rules: self.additional_rules.clone(),
            custom_scope: self.custom_scope,
            protect_http: self.protected_links.http,
            protect_https: self.protected_links.https,
            protect_other_links: self.protected_links.other,
            protect_license_files: self.settings.protect_license_files,
            skip_contents: self.skip_contents,
            skip_names: self.skip_names,
            skip_git: self.settings.skip_git,
            respect_gitignore: self.settings.respect_gitignore,
            include_folders: self.include_folders.clone(),
            exclude_folders: self.exclude_folders.clone(),
            include_extensions: self.include_extensions.clone(),
            exclude_extensions: self.exclude_extensions.clone(),
            max_file_size_mib: self.settings.max_file_size_mib,
            verify_after_export: self.verify_after_export,
            git_mode: self.git_config.mode,
        };
        match preset::save_preset(&path, &p) {
            Ok(()) => self.set_status(
                format!("Preset saved to {}", path.display()),
                StatusTone::Success,
            ),
            Err(error) => self.set_status(error, StatusTone::Error),
        }
    }

    fn load_preset_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Load M7Scan preset")
            .add_filter("M7Scan Preset", &["json"])
            .pick_file()
        else {
            return;
        };
        match preset::load_preset(&path) {
            Ok(p) => {
                self.protected_links = p.link_protection();
                self.find = p.find;
                self.replace = p.replace;
                self.settings.case_sensitive = p.case_sensitive;
                self.settings.preserve_case = p.preserve_case;
                self.settings.whole_word = p.whole_word;
                self.auto_expand_variants = p.auto_expand_variants;
                self.disabled_variants = p.disabled_variants;
                self.additional_rules = p.additional_rules;
                self.custom_scope = p.custom_scope;
                self.settings.protect_license_files = p.protect_license_files;
                self.skip_contents = p.skip_contents;
                self.skip_names = p.skip_names;
                self.settings.skip_git = p.skip_git;
                self.settings.respect_gitignore = p.respect_gitignore;
                self.include_folders = p.include_folders;
                self.exclude_folders = p.exclude_folders;
                self.include_extensions = p.include_extensions;
                self.exclude_extensions = p.exclude_extensions;
                self.settings.max_file_size_mib = p.max_file_size_mib;
                self.verify_after_export = p.verify_after_export;
                self.git_config.mode = p.git_mode;
                self.persist_settings();
                self.set_status(
                    format!("Preset loaded from {}", path.display()),
                    StatusTone::Success,
                );
            }
            Err(error) => self.set_status(error, StatusTone::Error),
        }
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

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Enter)) {
            self.start_preview();
        }
    }

    fn show_header(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        ui.horizontal_wrapped(|ui| {
            theme::badge(ui, "M7S", p.accent_text, p.accent);
            ui.label(RichText::new("M7Scan").size(22.0).strong());
            ui.label(
                RichText::new("Bulk Find & Replace  •  Open-Source Repo Rebrander").color(p.muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut changed = false;
                egui::ComboBox::from_id_salt("appearance")
                    .selected_text(format!("Theme: {}", self.settings.appearance.label()))
                    .width(120.0)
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
                    theme::apply_theme(&ctx, self.settings.appearance);
                    self.persist_settings();
                }
                if ui
                    .add_enabled(
                        !self.scanning && !self.exporting,
                        egui::Button::new("Restore..."),
                    )
                    .on_hover_text("Restore an .m7scan-recovery-* backup folder")
                    .clicked()
                {
                    self.pick_and_restore_recovery();
                }
                if ui.button("Save Preset").clicked() {
                    self.save_preset_dialog();
                }
                if ui.button("Load Preset").clicked() {
                    self.load_preset_dialog();
                }
            });
        });
        ui.add_space(4.0);
        ui.separator();
    }

    fn show_source_card(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        theme::card_frame(ui).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("1. Source").size(15.0).strong());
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
                        egui::Button::new("Clear"),
                    )
                    .clicked()
                {
                    self.inputs.clear();
                    self.excluded_paths.clear();
                    self.refresh_inventory();
                    self.clear_plan();
                    self.summary = None;
                    self.preview_options = None;
                    self.set_status("Selected items cleared.", StatusTone::Neutral);
                }
                if let Some(info) = &self.git_info
                    && info.has_repo
                {
                    theme::badge(
                        ui,
                        &format!("Git: {} ({} commits)", info.branch, info.commit_count),
                        p.accent,
                        p.faint_bg_or_card(ui),
                    );
                }
            });
            if self.inputs.is_empty() {
                ui.label(
                    RichText::new("Drag & drop a project folder or files anywhere here.")
                        .color(p.muted),
                );
                return;
            }
            let mut remove = None;
            egui::ScrollArea::vertical()
                .id_salt("input_list")
                .max_height(84.0)
                .show(ui, |ui| {
                    for (index, path) in self.inputs.iter().enumerate() {
                        ui.horizontal(|ui| {
                            let kind = if path.is_dir() { "Folder" } else { "File" };
                            theme::badge(ui, kind, p.muted, ui.visuals().faint_bg_color);
                            ui.add_sized(
                                [ui.available_width() - 74.0, 20.0],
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

            if self.inventory_receiver.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Counting files and folders...").color(p.muted));
                });
            }
            let mut refresh = false;
            if let Some(inventory) = &self.inventory {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} files  •  {} folders  •  {} extensions",
                            inventory.files,
                            inventory.folders,
                            inventory.extensions.len()
                        ))
                        .small()
                        .color(p.muted),
                    );
                    if inventory.skipped > 0 {
                        ui.label(
                            RichText::new(format!("•  {} unreadable/links", inventory.skipped))
                                .small()
                                .color(p.warning),
                        );
                    }
                    if ui.small_button("Select all").clicked() {
                        self.excluded_paths.clear();
                    }
                    if ui.small_button("Refresh").clicked() {
                        refresh = true;
                    }
                });
                egui::CollapsingHeader::new(format!(
                    "Browse & untick files ({} explicitly unticked)",
                    self.excluded_paths.len()
                ))
                .id_salt("browse_tree")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Filter:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.inventory_filter)
                                .hint_text("Filter file or folder names...")
                                .desired_width(240.0),
                        );
                        if !self.inventory_filter.is_empty() && ui.small_button("Clear").clicked() {
                            self.inventory_filter.clear();
                        }
                    });
                    egui::ScrollArea::vertical()
                        .id_salt("file_inventory_tree")
                        .max_height(210.0)
                        .show(ui, |ui| {
                            inventory.show_tree(
                                ui,
                                &mut self.excluded_paths,
                                &self.inventory_filter,
                            );
                        });
                    egui::CollapsingHeader::new("Extensions breakdown").show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("ext_breakdown")
                            .max_height(120.0)
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for (ext, count) in &inventory.extensions {
                                        theme::badge(
                                            ui,
                                            &format!("{ext}: {count}"),
                                            p.muted,
                                            ui.visuals().faint_bg_color,
                                        );
                                    }
                                });
                            });
                    });
                });
            }
            if refresh {
                self.refresh_inventory();
            }
        });
    }

    fn show_rules_card(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        theme::card_frame(ui).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("2. Brand & Rules").size(15.0).strong());
                ui.label(RichText::new("Ctrl+Enter to preview").small().color(p.muted));
            });
            ui.columns(2, |cols| {
                cols[0].label(RichText::new("Old Brand / Find").strong());
                cols[0].add(
                    egui::TextEdit::singleline(&mut self.find)
                        .hint_text("e.g. abc or My Cool App")
                        .desired_width(f32::INFINITY),
                );
                cols[1].label(RichText::new("New Brand / Replace with").strong());
                cols[1].add(
                    egui::TextEdit::singleline(&mut self.replace)
                        .hint_text("e.g. xyz or Super Scan")
                        .desired_width(f32::INFINITY),
                );
            });
            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(&mut self.settings.case_sensitive, "Match case")
                    .changed()
                {
                    self.persist_settings();
                }
                if ui
                    .add_enabled(
                        !self.settings.case_sensitive,
                        egui::Checkbox::new(&mut self.settings.preserve_case, "Preserve case"),
                    )
                    .on_hover_text("Matches ABC -> XYZ, Abc -> Xyz, abc -> xyz automatically")
                    .changed()
                {
                    self.persist_settings();
                }
                if ui
                    .checkbox(&mut self.settings.whole_word, "Whole word")
                    .on_hover_text("Only match at identifier boundaries (avoids abc inside abacus)")
                    .changed()
                {
                    self.persist_settings();
                }
                ui.checkbox(&mut self.auto_expand_variants, "Auto-expand variants")
                    .on_hover_text(
                        "Automatically generate PascalCase, camelCase, kebab-case, snake_case, UPPER, and flat variants",
                    );
            });

            if self.auto_expand_variants && !self.find.is_empty() {
                let variants = brand_rules::expand_brand_variants(&self.find, &self.replace);
                ui.add_space(2.0);
                ui.label(RichText::new("Generated variant rules (click to toggle):").small().color(p.muted));
                ui.horizontal_wrapped(|ui| {
                    for variant in variants {
                        let key = variant.kind.key().to_owned();
                        let enabled = !self.disabled_variants.contains(&key);
                        let label = format!("{}: {} -> {}", variant.kind.label(), variant.find, variant.replace);
                        if ui.selectable_label(enabled, RichText::new(label).small()).clicked() {
                            if enabled {
                                self.disabled_variants.insert(key);
                            } else {
                                self.disabled_variants.remove(&key);
                            }
                        }
                    }
                });
            }

            let mut remove = None;
            let mut move_up = None;
            let mut move_down = None;
            if !self.additional_rules.is_empty() {
                ui.separator();
                ui.label(
                    RichText::new("Additional ordered rules (run top to bottom):")
                        .small()
                        .color(p.muted),
                );
            }
            let total = self.additional_rules.len();
            for (index, (find, replace)) in self.additional_rules.iter_mut().enumerate() {
                ui.push_id(index, |ui| {
                    ui.horizontal(|ui| {
                        let width = ((ui.available_width() - 150.0) / 2.0).max(70.0);
                        ui.add_sized(
                            [width, 24.0],
                            egui::TextEdit::singleline(find).hint_text("Find"),
                        );
                        ui.add_sized(
                            [width, 24.0],
                            egui::TextEdit::singleline(replace).hint_text("Replace with"),
                        );
                        if ui.add_enabled(index > 0, egui::Button::new("Up")).clicked() {
                            move_up = Some(index);
                        }
                        if ui
                            .add_enabled(index + 1 < total, egui::Button::new("Dn"))
                            .clicked()
                        {
                            move_down = Some(index);
                        }
                        if ui.button("X").clicked() {
                            remove = Some(index);
                        }
                    });
                });
            }
            if let Some(i) = move_up {
                self.additional_rules.swap(i, i - 1);
            }
            if let Some(i) = move_down {
                self.additional_rules.swap(i, i + 1);
            }
            if let Some(i) = remove {
                self.additional_rules.remove(i);
            }
            ui.horizontal(|ui| {
                if ui.small_button("+ Add replacement rule").clicked() {
                    self.additional_rules.push(Default::default());
                }
            });
        });
    }

    fn show_results_card(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        let stale = self.summary.is_some() && self.preview_is_stale();
        if stale {
            egui::Frame::new()
                .fill(p.warning_bg)
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Inputs, rules, or options changed. Run Preview Changes again to update results.")
                            .color(p.warning)
                            .strong(),
                    );
                });
            ui.add_space(4.0);
        }

        if let Some(summary) = &self.summary {
            let bin_alerts = summary
                .skipped_examples
                .iter()
                .filter(|s| s.contains_find_term)
                .count();
            ui.horizontal_wrapped(|ui| {
                theme::kpi_card(
                    ui,
                    "Files to Edit",
                    &summary.matched_files.len().to_string(),
                    p.accent,
                );
                theme::kpi_card(
                    ui,
                    "Replacements",
                    &summary.match_count.to_string(),
                    p.success,
                );
                theme::kpi_card(
                    ui,
                    "Path Renames",
                    &summary.path_match_count.to_string(),
                    p.accent,
                );
                theme::kpi_card(
                    ui,
                    "Skipped / Manual",
                    &format!(
                        "{}{}",
                        summary.skipped_count,
                        if bin_alerts > 0 {
                            format!(" ({bin_alerts}!)")
                        } else {
                            String::new()
                        }
                    ),
                    if bin_alerts > 0 { p.warning } else { p.muted },
                );
                if let Some(v) = &self.verification {
                    let left = v.total_leftovers();
                    theme::kpi_card(
                        ui,
                        "Leftovers",
                        &left.to_string(),
                        if left == 0 { p.success } else { p.danger },
                    );
                }
            });
            ui.add_space(4.0);
        } else if self.verification.is_none() {
            return;
        }

        theme::card_frame(ui).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("3. Results & Audit").size(15.0).strong());
                ui.separator();
                let diff_count = self.summary.as_ref().map_or(0, |s| s.examples.len());
                let path_count = self.summary.as_ref().map_or(0, |s| s.path_match_count);
                let skip_count = self.summary.as_ref().map_or(0, |s| s.skipped_count);
                let leftover_count = self
                    .verification
                    .as_ref()
                    .map_or(0, |v| v.total_leftovers());
                ui.selectable_value(
                    &mut self.active_tab,
                    ResultTab::Diffs,
                    format!("Content Diffs ({diff_count})"),
                );
                ui.selectable_value(
                    &mut self.active_tab,
                    ResultTab::Paths,
                    format!("Renamed Paths ({path_count})"),
                );
                ui.selectable_value(
                    &mut self.active_tab,
                    ResultTab::Skipped,
                    format!("Skipped & Manual ({skip_count})"),
                );
                ui.selectable_value(
                    &mut self.active_tab,
                    ResultTab::Leftovers,
                    format!("Leftover Audit ({leftover_count})"),
                );
            });
            ui.separator();
            match self.active_tab {
                ResultTab::Diffs => self.show_diffs_tab(ui),
                ResultTab::Paths => self.show_paths_tab(ui),
                ResultTab::Skipped => self.show_skipped_tab(ui),
                ResultTab::Leftovers => self.show_leftovers_tab(ui),
            }
        });
    }

    fn show_diffs_tab(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        let Some(summary) = &self.summary else {
            ui.label(RichText::new("Run Preview Changes to inspect content diffs.").color(p.muted));
            return;
        };
        if summary.examples.is_empty() {
            ui.label(RichText::new("No content preview examples matched.").color(p.muted));
            return;
        }
        ui.horizontal(|ui| {
            ui.label("Search:");
            ui.add(
                egui::TextEdit::singleline(&mut self.diff_filter)
                    .hint_text("Filter diffs by file path or text...")
                    .desired_width(260.0),
            );
            ui.label(
                RichText::new(format!(
                    "Showing up to {} sample(s) • {} read • {:.1}s",
                    summary.examples.len(),
                    format_bytes(summary.total_bytes),
                    summary.elapsed.as_secs_f32()
                ))
                .small()
                .color(p.muted),
            );
        });
        let needle = self.diff_filter.trim().to_lowercase();
        egui::ScrollArea::vertical()
            .id_salt("diffs_scroll")
            .max_height(300.0)
            .show(ui, |ui| {
                for ex in &summary.examples {
                    if !needle.is_empty()
                        && !ex.path.to_lowercase().contains(&needle)
                        && !ex.before.to_lowercase().contains(&needle)
                        && !ex.after.to_lowercase().contains(&needle)
                    {
                        continue;
                    }
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&ex.path).strong());
                            theme::badge(
                                ui,
                                &format!("{} match(es)", ex.occurrences),
                                p.accent,
                                ui.visuals().faint_bg_color,
                            );
                        });
                        let before_job = theme::highlighted_diff_job(
                            &format!("- {}", ex.before),
                            &ex.matched_terms,
                            ui.visuals().text_color(),
                            p.diff_old_fg,
                            p.diff_old_bg,
                        );
                        let after_job = theme::highlighted_diff_job(
                            &format!("+ {}", ex.after),
                            &ex.replacement_terms,
                            ui.visuals().text_color(),
                            p.diff_new_fg,
                            p.diff_new_bg,
                        );
                        ui.label(before_job);
                        ui.label(after_job);
                    });
                }
            });
    }

    fn show_paths_tab(&self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        let Some(summary) = &self.summary else {
            ui.label(RichText::new("Run Preview Changes to inspect path renames.").color(p.muted));
            return;
        };
        if summary.matched_paths.is_empty() {
            ui.label(RichText::new("No file or folder names matched.").color(p.muted));
            return;
        }
        let options = self.preview_options.as_ref();
        egui::ScrollArea::vertical()
            .id_salt("paths_scroll")
            .max_height(260.0)
            .show(ui, |ui| {
                for path in summary.matched_paths.iter().take(200) {
                    let leaf = path.file_name().unwrap_or_default();
                    let new_leaf = options
                        .map(|opt| scanner::name_change(leaf, opt).0)
                        .unwrap_or_else(|| leaf.to_os_string());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(path.display().to_string()).color(p.muted));
                        ui.label(RichText::new("->").strong());
                        ui.label(
                            RichText::new(new_leaf.to_string_lossy().into_owned())
                                .strong()
                                .color(p.success),
                        );
                    });
                }
                if summary.matched_paths.len() > 200 {
                    ui.weak("Additional renamed paths are listed in the saved JSON report.");
                }
            });
    }

    fn show_skipped_tab(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        let Some(summary) = &self.summary else {
            ui.label(RichText::new("Run Preview Changes to inspect skipped files.").color(p.muted));
            return;
        };
        if summary.skipped_examples.is_empty() {
            ui.label(RichText::new("No files were skipped.").color(p.success));
            return;
        }
        let mut counts: BTreeMap<SkipCategory, usize> = BTreeMap::new();
        for item in &summary.skipped_examples {
            *counts.entry(item.category).or_default() += 1;
        }
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.skip_filter)
                    .hint_text("Filter skipped paths...")
                    .desired_width(190.0),
            );
            ui.checkbox(&mut self.skip_only_flagged, "Flagged only (alerts/assets)");
            if ui
                .selectable_label(self.skip_category_filter.is_none(), "All")
                .clicked()
            {
                self.skip_category_filter = None;
            }
            for (cat, count) in counts {
                if ui
                    .selectable_label(
                        self.skip_category_filter == Some(cat),
                        format!("{} ({count})", cat.label()),
                    )
                    .clicked()
                {
                    self.skip_category_filter = Some(cat);
                }
            }
        });
        let needle = self.skip_filter.trim().to_lowercase();
        egui::ScrollArea::vertical()
            .id_salt("skips_scroll")
            .max_height(260.0)
            .show(ui, |ui| {
                let mut shown = 0usize;
                for item in &summary.skipped_examples {
                    if self
                        .skip_category_filter
                        .is_some_and(|c| c != item.category)
                    {
                        continue;
                    }
                    if self.skip_only_flagged && !item.contains_find_term && !item.is_branding_asset
                    {
                        continue;
                    }
                    if !needle.is_empty()
                        && !item.path.to_lowercase().contains(&needle)
                        && !item.reason.to_lowercase().contains(&needle)
                    {
                        continue;
                    }
                    ui.horizontal_wrapped(|ui| {
                        if item.contains_find_term {
                            theme::badge(ui, "TERM INSIDE", p.danger, p.danger_bg);
                        }
                        if item.is_branding_asset {
                            theme::badge(ui, "BRAND ASSET", p.warning, p.warning_bg);
                        }
                        theme::badge(
                            ui,
                            item.category.label(),
                            p.muted,
                            ui.visuals().faint_bg_color,
                        );
                        ui.label(RichText::new(&item.path).strong());
                        ui.label(RichText::new(&item.reason).small().color(p.muted));
                    });
                    shown += 1;
                    if shown >= 150 {
                        ui.weak("Showing first 150 entries; save JSON report for the full list.");
                        break;
                    }
                }
            });
    }

    fn show_leftovers_tab(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        if self.verification_receiver.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Auditing files, binaries, and Git metadata for remaining matches...");
            });
            return;
        }
        let Some(verification) = &self.verification else {
            ui.label(
                RichText::new("Export a copy or Apply in Same Folder (with 'Verify after apply' enabled) to run the Zero-Leftover Audit.")
                    .color(p.muted),
            );
            return;
        };
        if verification.total_leftovers() == 0 {
            egui::Frame::new()
                .fill(p.success_bg)
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(
                            "0 leftovers — Clean rebrand across text files, names, binaries, and Git!",
                        )
                        .strong()
                        .color(p.success),
                    );
                });
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "Content: {}  •  Path names: {}  •  Binary alerts: {}  •  Git: {}",
                verification.hits,
                verification.name_hits,
                verification.binary_alerts,
                verification.git_leftovers.len()
            ));
            ui.add(
                egui::TextEdit::singleline(&mut self.leftover_filter)
                    .hint_text("Filter leftovers...")
                    .desired_width(200.0),
            );
        });
        let needle = self.leftover_filter.trim().to_lowercase();
        let mut open_target: Option<PathBuf> = None;
        let mut copy_target: Option<String> = None;
        egui::ScrollArea::vertical()
            .id_salt("leftovers_scroll")
            .max_height(260.0)
            .show(ui, |ui| {
                for entry in verification.leftovers.iter().take(200) {
                    if !needle.is_empty()
                        && !entry.path.to_lowercase().contains(&needle)
                        && !entry.reason.to_lowercase().contains(&needle)
                    {
                        continue;
                    }
                    ui.horizontal_wrapped(|ui| {
                        let (fg, bg) = if entry.kind.starts_with("git_") {
                            (p.warning, p.warning_bg)
                        } else if entry.kind == "binary_alert" {
                            (p.danger, p.danger_bg)
                        } else {
                            (p.accent, ui.visuals().faint_bg_color)
                        };
                        theme::badge(ui, &entry.kind, fg, bg);
                        ui.label(RichText::new(&entry.path).strong());
                        if entry.matches > 1 {
                            theme::badge(
                                ui,
                                &format!("{}x", entry.matches),
                                p.muted,
                                ui.visuals().faint_bg_color,
                            );
                        }
                        ui.label(RichText::new(&entry.reason).small().color(p.muted));
                        if ui.small_button("Copy").clicked() {
                            copy_target = Some(entry.path.clone());
                        }
                        if !entry.kind.starts_with("git_") && ui.small_button("Open").clicked() {
                            open_target = Some(PathBuf::from(&entry.path));
                        }
                    });
                }
            });
        if let Some(text) = copy_target {
            ui.ctx().copy_text(text);
            self.set_status("Copied leftover path to clipboard.", StatusTone::Neutral);
        }
        if let Some(path) = open_target {
            self.open_in_explorer(&path);
        }
    }

    fn show_inspector(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        ui.label(RichText::new("Options & Git").size(16.0).strong());
        ui.separator();

        ui.label(RichText::new("Scope mode").strong());
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.custom_scope, false, "All Modify");
            ui.selectable_value(&mut self.custom_scope, true, "Custom");
        });
        if !self.custom_scope {
            ui.label(
                RichText::new("Scans all checked items including names, links, and supported archives. Use Git Rebranding below to handle .git safely.")
                    .small()
                    .color(p.muted),
            );
        }

        ui.separator();
        ui.label(RichText::new("Protection").strong());
        if ui
            .checkbox(
                &mut self.settings.protect_license_files,
                "Protect LICENSE / NOTICE / COPYING",
            )
            .on_hover_text("Keep open-source attribution and license files untouched (recommended)")
            .changed()
        {
            self.persist_settings();
        }
        if ui
            .checkbox(
                &mut self.settings.detect_binary_leftovers,
                "Probe binaries for leftover text",
            )
            .on_hover_text("Read-only scan for ASCII/UTF-16 matches inside skipped binary files")
            .changed()
        {
            self.persist_settings();
        }
        ui.checkbox(
            &mut self.verify_after_export,
            "Verify leftovers after apply",
        );

        ui.separator();
        ui.label(RichText::new("Git Rebranding").strong());
        if let Some(info) = &self.git_info {
            if !info.git_available {
                ui.label(
                    RichText::new("git.exe not found in PATH. Install Git for Windows to enable Git rebranding.")
                        .small()
                        .color(p.warning),
                );
            } else if info.has_repo {
                ui.label(
                    RichText::new(format!(
                        "Detected repo: branch '{}' • {} commits • {} remote(s)",
                        info.branch,
                        info.commit_count,
                        info.remotes.len()
                    ))
                    .small()
                    .color(p.accent),
                );
                if let Some((_, url)) = info.remotes.first() {
                    ui.label(
                        RichText::new(format!("origin: {url}"))
                            .small()
                            .color(p.muted),
                    );
                }
            } else {
                ui.label(
                    RichText::new("No .git folder detected.")
                        .small()
                        .color(p.muted),
                );
            }
        }
        for mode in [
            GitMode::LeaveUntouched,
            GitMode::FreshInit,
            GitMode::RewriteHistory,
        ] {
            ui.radio_value(&mut self.git_config.mode, mode, mode.label());
        }
        match self.git_config.mode {
            GitMode::LeaveUntouched => {
                ui.label(
                    RichText::new(
                        "Existing .git history, authors, and remotes will stay unchanged.",
                    )
                    .small()
                    .color(p.muted),
                );
            }
            GitMode::FreshInit => {
                ui.label(
                    RichText::new("Cleanest & fastest for zero leftovers: replaces old .git with a fresh repo & initial commit.")
                        .small()
                        .color(p.success),
                );
                ui.label("Branch");
                ui.text_edit_singleline(&mut self.git_config.branch);
                ui.label("Author name");
                ui.add(
                    egui::TextEdit::singleline(&mut self.git_config.author_name)
                        .hint_text("Your Name"),
                );
                ui.label("Author email");
                ui.add(
                    egui::TextEdit::singleline(&mut self.git_config.author_email)
                        .hint_text("you@example.com"),
                );
                ui.label("Initial commit message");
                ui.text_edit_singleline(&mut self.git_config.commit_message);
                ui.label("New origin URL (optional)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.git_config.remote_origin)
                        .hint_text("https://github.com/you/xyz.git"),
                );
            }
            GitMode::RewriteHistory => {
                ui.label(
                    RichText::new("Rewrites commit messages, authors, branches, tags & remotes via git fast-export. Historical file snapshots stay as-is — use Fresh Git repo for zero leftovers.")
                        .small()
                        .color(p.warning),
                );
                ui.checkbox(
                    &mut self.git_config.rewrite_messages,
                    "Rewrite commit & tag messages",
                );
                ui.checkbox(
                    &mut self.git_config.rewrite_refs,
                    "Rewrite branch & tag names",
                );
                ui.checkbox(
                    &mut self.git_config.replace_remote_urls,
                    "Rewrite remote URLs using rules",
                );
                ui.label("Override author name (optional)");
                ui.text_edit_singleline(&mut self.git_config.author_name);
                ui.label("Override author email (optional)");
                ui.text_edit_singleline(&mut self.git_config.author_email);
                ui.label("Override origin URL (optional)");
                ui.text_edit_singleline(&mut self.git_config.remote_origin);
            }
        }

        ui.separator();
        ui.label(RichText::new("File Size Limit").strong());
        if ui
            .add(egui::Slider::new(&mut self.settings.max_file_size_mib, 1..=512).suffix(" MiB"))
            .changed()
        {
            self.persist_settings();
        }

        if self.custom_scope {
            ui.separator();
            ui.label(RichText::new("Protect links").strong());
            ui.checkbox(&mut self.protected_links.https, "HTTPS links");
            ui.checkbox(&mut self.protected_links.http, "HTTP links");
            ui.checkbox(
                &mut self.protected_links.other,
                "Other schemes (wss/ws/ftp/git@)",
            );

            ui.separator();
            ui.label(RichText::new("Skip options").strong());
            ui.checkbox(&mut self.skip_contents, "Skip file contents");
            ui.checkbox(&mut self.skip_names, "Skip file and folder names");
            if ui
                .checkbox(&mut self.settings.skip_git, "Skip .git internals")
                .changed()
            {
                self.persist_settings();
            }
            if ui
                .checkbox(&mut self.settings.respect_gitignore, "Respect .gitignore")
                .changed()
            {
                self.persist_settings();
            }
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
    }

    fn show_bottom_bar(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        let stale = self.preview_is_stale();
        let can_preview = !self.scanning
            && !self.exporting
            && self.inventory_receiver.is_none()
            && !self.inputs.is_empty()
            && self.has_any_rule();
        let can_apply =
            self.preview_ready && !stale && !self.exporting && self.verification_receiver.is_none();
        let single_folder = self.single_folder_input().is_some();
        let can_report = self.report_snapshot.is_some() || (!stale && self.summary.is_some());

        ui.horizontal_wrapped(|ui| {
            let preview_btn = egui::Button::new(
                RichText::new("Preview Changes")
                    .strong()
                    .color(if can_preview { p.accent_text } else { p.muted }),
            )
            .fill(if can_preview {
                p.accent
            } else {
                ui.visuals().faint_bg_color
            });
            if ui.add_enabled(can_preview, preview_btn).clicked() {
                self.start_preview();
            }
            if ui
                .add_enabled(can_apply, egui::Button::new("Export Copy..."))
                .on_hover_text("Create a separate rebranded copy (source stays untouched)")
                .clicked()
            {
                self.export_copy();
            }
            if ui
                .add_enabled(
                    can_apply && single_folder,
                    egui::Button::new("Apply in Same Folder..."),
                )
                .on_hover_text("Modify folder in place with automatic recovery backup")
                .clicked()
            {
                self.confirm_in_place();
            }
            if let Some(out) = self.last_export_path.clone()
                && ui.button("Open Result").clicked()
            {
                self.open_in_explorer(&out);
            }
            if can_report && ui.button("Save Report...").clicked() {
                self.save_report();
            }
            if self.last_export_path.is_some()
                && self.verification_receiver.is_none()
                && ui.button("Verify Again").clicked()
            {
                self.start_verification();
            }
            if let Some(recovery) = self.settings.last_recovery_path.clone()
                && recovery.exists()
                && ui
                    .add_enabled(
                        !self.scanning && !self.exporting,
                        egui::Button::new("Restore Last"),
                    )
                    .clicked()
            {
                self.restore_recovery_path(recovery);
            }
        });

        if self.scanning {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "Scanning: {} items • {} text files • {} matches • {}",
                    self.progress.visited,
                    self.progress.text_scanned,
                    self.progress.matches,
                    format_bytes(self.progress.bytes_read)
                ));
                if ui.small_button("Cancel").clicked()
                    && let Some(cancel) = &self.cancel
                {
                    cancel.store(true, Ordering::Relaxed);
                }
            });
        } else if self.exporting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "Applying: {} copied • {} changed • {} renamed • {} skipped • {}",
                    self.export_progress.files_copied,
                    self.export_progress.changed_files,
                    self.export_progress.renamed_paths,
                    self.export_progress.skipped_entries,
                    format_bytes(self.export_progress.bytes_copied)
                ));
                if ui.small_button("Cancel").clicked()
                    && let Some(cancel) = &self.export_cancel
                {
                    cancel.store(true, Ordering::Relaxed);
                }
            });
        } else {
            let color = match self.status_tone {
                StatusTone::Neutral => p.muted,
                StatusTone::Success => p.success,
                StatusTone::Warning => p.warning,
                StatusTone::Error => p.danger,
            };
            ui.label(RichText::new(&self.status).small().color(color));
        }
    }
}

trait PaletteExt {
    fn faint_bg_or_card(&self, ui: &egui::Ui) -> egui::Color32;
}

impl PaletteExt for theme::Palette {
    fn faint_bg_or_card(&self, ui: &egui::Ui) -> egui::Color32 {
        ui.visuals().faint_bg_color
    }
}

impl eframe::App for M7ScanApp {
    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root_ui.ctx().clone();
        self.receive_background();
        self.process_drop(&ctx);
        self.handle_shortcuts(&ctx);

        egui::Panel::bottom("action_bar").show(root_ui, |ui| {
            ui.add_space(4.0);
            self.show_bottom_bar(ui);
            ui.add_space(4.0);
        });
        egui::Panel::right("options_panel")
            .default_size(285.0)
            .min_size(240.0)
            .resizable(true)
            .show(root_ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("inspector_scroll")
                    .show(ui, |ui| {
                        self.show_inspector(ui);
                    });
            });
        egui::CentralPanel::default().show(root_ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("main_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.show_header(ui);
                    ui.add_space(6.0);
                    self.show_source_card(ui);
                    ui.add_space(8.0);
                    self.show_rules_card(ui);
                    ui.add_space(8.0);
                    self.show_results_card(ui);
                });
        });

        if self.scanning
            || self.exporting
            || self.inventory_receiver.is_some()
            || self.git_info_receiver.is_some()
            || self.verification_receiver.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}
