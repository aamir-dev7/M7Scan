use eframe::egui;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const PAGE_SIZE: usize = 100;

#[derive(Default)]
pub struct Inventory {
    roots: Vec<Entry>,
    pub files: usize,
    pub folders: usize,
    pub skipped: usize,
    pub extensions: BTreeMap<String, usize>,
}

struct Entry {
    path: PathBuf,
    name: String,
    directory: bool,
    children: Vec<Entry>,
}

impl Inventory {
    pub fn read(inputs: Vec<PathBuf>, cancel: &AtomicBool) -> Result<Self, String> {
        let inputs = crate::scanner::normalize_inputs(inputs)?;
        let mut inventory = Self::default();
        for path in inputs {
            if let Some(root) = inventory.read_entry(path, cancel) {
                if root.directory {
                    inventory.folders -= 1;
                }
                inventory.roots.push(root);
            }
        }
        Ok(inventory)
    }

    fn read_entry(&mut self, path: PathBuf, cancel: &AtomicBool) -> Option<Entry> {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) if !crate::scanner::is_reparse_point(&metadata) => metadata,
            _ => {
                self.skipped += 1;
                return None;
            }
        };
        let directory = metadata.is_dir();
        if !directory && !metadata.is_file() {
            self.skipped += 1;
            return None;
        }
        let mut children = Vec::new();
        if directory {
            self.folders += 1;
            match fs::read_dir(&path) {
                Ok(entries) => {
                    for entry in entries {
                        if cancel.load(Ordering::Relaxed) {
                            return None;
                        }
                        match entry {
                            Ok(entry) => {
                                if let Some(child) = self.read_entry(entry.path(), cancel) {
                                    children.push(child);
                                }
                            }
                            Err(_) => self.skipped += 1,
                        }
                    }
                }
                Err(_) => self.skipped += 1,
            }
            children.sort_by(|a, b| {
                b.directory
                    .cmp(&a.directory)
                    .then_with(|| a.name.cmp(&b.name))
            });
        } else {
            self.files += 1;
            *self
                .extensions
                .entry(crate::scanner::extension_name(&path))
                .or_default() += 1;
        }
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        Some(Entry {
            path,
            name,
            directory,
            children,
        })
    }

    pub fn show_tree(
        &self,
        ui: &mut egui::Ui,
        excluded: &mut BTreeSet<PathBuf>,
        filter: &str,
    ) -> bool {
        let needle = filter.trim().to_lowercase();
        show_entries(ui, &self.roots, Path::new(""), false, excluded, &needle)
    }
}

fn entry_matches_filter(entry: &Entry, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if entry.name.to_lowercase().contains(needle) {
        return true;
    }
    entry
        .children
        .iter()
        .any(|c| entry_matches_filter(c, needle))
}

fn show_entries(
    ui: &mut egui::Ui,
    entries: &[Entry],
    parent: &Path,
    inherited: bool,
    excluded: &mut BTreeSet<PathBuf>,
    needle: &str,
) -> bool {
    let id = ui.make_persistent_id(("inventory page", parent));
    let limit = ui
        .data(|data| data.get_temp::<usize>(id))
        .unwrap_or(PAGE_SIZE);
    let mut changed = false;
    let filtered: Vec<&Entry> = entries
        .iter()
        .filter(|entry| entry_matches_filter(entry, needle))
        .collect();
    for entry in filtered.iter().take(limit).copied() {
        let explicitly_excluded = excluded.contains(&entry.path);
        let mut checked = !inherited && !explicitly_excluded;
        ui.push_id(&entry.path, |ui| {
            if entry.directory {
                let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
                    ui.ctx(),
                    ui.make_persistent_id("folder"),
                    parent.as_os_str().is_empty(),
                );
                if !needle.is_empty() {
                    state.set_open(true);
                }
                state
                    .show_header(ui, |ui| {
                        if ui
                            .add_enabled(!inherited, egui::Checkbox::new(&mut checked, ""))
                            .on_hover_text("Include folder in replacement")
                            .changed()
                        {
                            changed = true;
                        }
                        ui.label(&entry.name)
                            .on_hover_text(entry.path.display().to_string());
                        if checked
                            && excluded
                                .iter()
                                .any(|path| path.starts_with(&entry.path) && path != &entry.path)
                        {
                            ui.weak("some items excluded");
                        }
                    })
                    .body(|ui| {
                        changed |= show_entries(
                            ui,
                            &entry.children,
                            &entry.path,
                            !checked,
                            excluded,
                            needle,
                        );
                    });
            } else {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!inherited, egui::Checkbox::new(&mut checked, ""))
                        .on_hover_text("Include file in replacement")
                        .changed()
                    {
                        changed = true;
                    }
                    ui.label(&entry.name)
                        .on_hover_text(entry.path.display().to_string());
                });
            }
        });
        if !inherited && checked == explicitly_excluded {
            if checked {
                excluded.remove(&entry.path);
            } else {
                excluded.insert(entry.path.clone());
            }
        }
    }
    if filtered.len() > limit
        && ui
            .button(format!("Show more ({} remaining)", filtered.len() - limit))
            .clicked()
    {
        ui.data_mut(|data| data.insert_temp(id, limit + PAGE_SIZE));
    }
    changed
}
