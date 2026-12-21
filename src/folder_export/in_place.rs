use super::*;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct MoveStep {
    from: PathBuf,
    to: PathBuf,
    #[serde(skip)]
    original: Option<PlannedFile>,
}

pub fn restore_in_same_folder(recovery: &Path) -> Result<usize, String> {
    let recovery = recovery
        .canonicalize()
        .map_err(|error| format!("Could not open recovery folder: {error}"))?;
    let name = recovery
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if !name.starts_with(".m7scan-recovery-") || recovery.join("restored.json").exists() {
        return Err("This is not an active M7Scan recovery folder.".to_owned());
    }
    let parent = recovery
        .parent()
        .ok_or("Recovery folder has no parent directory.")?
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let manifest = fs::read(recovery.join("recovery.json"))
        .map_err(|error| format!("Could not read recovery plan: {error}"))?;
    let steps: Vec<MoveStep> = serde_json::from_slice(&manifest)
        .map_err(|error| format!("Recovery plan is invalid: {error}"))?;
    let source_root = find_source_root(&steps, &recovery, &parent)?;
    for step in &steps {
        validate_recovery_path(&step.from, &recovery, &source_root)?;
        validate_recovery_path(&step.to, &recovery, &source_root)?;
    }

    // If a Git rebrand ran during apply, move the newly created/rewritten .git aside before restoring.
    let git_meta_path = recovery.join("git-recovery.json");
    if git_meta_path.exists() {
        let current_git = source_root.join(".git");
        let saved_new_git = recovery.join("git-rebranded");
        if current_git.exists() && !saved_new_git.exists() {
            crate::git_rebrand::clear_readonly_recursive(&current_git);
            if let Err(error) = rename_no_replace(&current_git, &saved_new_git) {
                return Err(format!(
                    "Could not move the rebranded .git folder aside for restore: {error}"
                ));
            }
        }
    }

    let mut restored = Vec::new();
    for step in steps.iter().rev() {
        let from = &step.to;
        let to = &step.from;
        if fs::symlink_metadata(from).is_err() {
            return rollback_restore(
                &restored,
                format!("Expected recovery item is missing: {}", from.display()),
            );
        }
        match fs::symlink_metadata(to) {
            Ok(_) => {
                return rollback_restore(
                    &restored,
                    format!("Restore would overwrite an existing item: {}", to.display()),
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return rollback_restore(&restored, error.to_string()),
        }
        let meta = match fs::symlink_metadata(from) {
            Ok(meta) => meta,
            Err(error) => return rollback_restore(&restored, error.to_string()),
        };
        if is_reparse_point(&meta) {
            return rollback_restore(
                &restored,
                format!(
                    "Recovery item is a link and cannot be restored safely: {}",
                    from.display()
                ),
            );
        }
        if let Some(to_parent) = to.parent() {
            let canonical_parent = match to_parent.canonicalize() {
                Ok(path) => path,
                Err(error) => {
                    return rollback_restore(
                        &restored,
                        format!("Restore destination is unavailable: {error}"),
                    );
                }
            };
            if !canonical_parent.starts_with(&recovery)
                && !canonical_parent.starts_with(&source_root)
            {
                return rollback_restore(
                    &restored,
                    "Restore destination escaped its source folder.".to_owned(),
                );
            }
        }
        if let Err(error) = rename_no_replace(from, to) {
            return rollback_restore(
                &restored,
                format!("Could not restore {}: {error}", to.display()),
            );
        }
        restored.push((from.to_owned(), to.to_owned()));
    }
    let mut marker = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(recovery.join("restored.json"))
        .map_err(|error| {
            format!("Files were restored, but could not record completion: {error}")
        })?;
    marker
        .write_all(b"{\"restored\":true}\n")
        .and_then(|_| marker.sync_all())
        .map_err(|error| format!("Files were restored, but completion record failed: {error}"))?;
    Ok(restored.len())
}

fn find_source_root(steps: &[MoveStep], recovery: &Path, parent: &Path) -> Result<PathBuf, String> {
    let mut root: Option<PathBuf> = None;
    for path in steps.iter().flat_map(|step| [&step.from, &step.to]) {
        if path.starts_with(recovery) {
            continue;
        }
        let relative = path
            .strip_prefix(parent)
            .map_err(|_| "Recovery plan contains a path outside its parent folder.")?;
        let first = relative
            .components()
            .next()
            .ok_or("Recovery plan contains an invalid source path.")?;
        let candidate = parent.join(first.as_os_str());
        if root.as_ref().is_some_and(|existing| existing != &candidate) {
            return Err("Recovery plan references more than one source folder.".to_owned());
        }
        root = Some(candidate);
    }
    let root = root.ok_or("Recovery plan has no source folder paths.")?;
    if !root.is_dir() || root.canonicalize().ok().as_deref() != Some(root.as_path()) {
        return Err("The original source folder is missing or has changed location.".to_owned());
    }
    Ok(root)
}

fn validate_recovery_path(path: &Path, recovery: &Path, source_root: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
        || !(path.starts_with(recovery) || path.starts_with(source_root))
    {
        return Err(format!(
            "Recovery plan contains an unsafe path: {}",
            path.display()
        ));
    }
    Ok(())
}

fn rollback_restore(moves: &[(PathBuf, PathBuf)], error: String) -> Result<usize, String> {
    for (from, to) in moves.iter().rev() {
        if let Err(rollback) = rename_no_replace(to, from) {
            return Err(format!(
                "{error} Restore rollback stopped at {}: {rollback}",
                from.display()
            ));
        }
    }
    Err(format!("{error} No partial restore was kept."))
}

impl MoveStep {
    fn new(from: PathBuf, to: PathBuf) -> Self {
        Self {
            from,
            to,
            original: None,
        }
    }
}

pub fn apply_in_same_folder(
    plan: FolderExportPlan,
    cancel: Arc<AtomicBool>,
    sender: Sender<FolderExportEvent>,
) {
    let result = apply(&plan, &cancel, &sender);
    let _ = sender.send(FolderExportEvent::Finished(result));
}

fn apply(
    plan: &FolderExportPlan,
    cancel: &AtomicBool,
    sender: &Sender<FolderExportEvent>,
) -> Result<FolderExportResult, String> {
    let root = plan
        .single_folder()
        .ok_or("Apply in Same Folder requires exactly one source folder.")?;
    check_path(root, root, true)?;
    let parent = root
        .parent()
        .ok_or("This folder has no parent for recovery files.")?;
    check_cancelled(cancel)?;
    let recovery = create_work_directory(parent, ".m7scan-recovery", "")?;
    let staged = prepare(plan, root, &recovery, cancel, sender)
        .map_err(|error| cleanup_staging(&recovery, error))?;
    let (steps, stats) = staged;
    commit(root, &recovery, &steps, cancel)?;
    let mut git_outcome = None;
    if plan.git_config.mode != GitMode::LeaveUntouched {
        let git_result = run_in_place_git(plan, root, &recovery, cancel);
        match git_result {
            Ok(outcome) => git_outcome = outcome,
            Err(error) => {
                // Roll back the git change and all file moves if Git rebrand failed.
                let new_git = root.join(".git");
                if new_git.exists() {
                    let _ = crate::git_rebrand::clear_readonly_and_remove(&new_git);
                }
                for step in steps.iter().rev() {
                    if let Err(rb) = rename_no_replace(&step.to, &step.from) {
                        return Err(format!(
                            "{error} Automatic rollback stopped at {}: {rb}. Backup: {}",
                            step.from.display(),
                            recovery.display()
                        ));
                    }
                }
                return Err(cleanup_staging(
                    &recovery,
                    format!("{error} All changes were rolled back."),
                ));
            }
        }
    }
    Ok(FolderExportResult {
        output_path: root.to_owned(),
        recovery_path: Some(recovery),
        files_copied: 0,
        bytes_copied: stats.bytes_copied,
        changed_files: stats.changed_files,
        renamed_paths: stats.renamed_paths,
        skipped_entries: 0,
        match_count: plan.match_count,
        git_outcome,
    })
}

fn run_in_place_git(
    plan: &FolderExportPlan,
    root: &Path,
    recovery: &Path,
    cancel: &AtomicBool,
) -> Result<Option<GitRebrandOutcome>, String> {
    let meta_path = recovery.join("git-recovery.json");
    let mode_label = serde_json::json!({ "mode": plan.git_config.mode });
    fs::write(&meta_path, mode_label.to_string()).map_err(|e| e.to_string())?;
    let original_git_backup = recovery.join("git-original");
    if plan.git_config.mode == GitMode::RewriteHistory && original_git_backup.exists() {
        // Restore a fresh working copy of original .git into root so fast-export reads original history.
        copy_dir_recursive(&original_git_backup, &root.join(".git"))?;
    }
    git_rebrand::apply_git_rebrand(root, &plan.git_config, &plan.git_rules(), cancel)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("Could not create {}: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("Could not read {}: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&src_path).map_err(|e| e.to_string())?;
        if is_reparse_point(&meta) {
            continue;
        }
        if meta.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path)
                .map_err(|e| format!("Could not copy {}: {e}", src_path.display()))?;
        }
    }
    Ok(())
}

fn prepare(
    plan: &FolderExportPlan,
    root: &Path,
    recovery: &Path,
    cancel: &AtomicBool,
    sender: &Sender<FolderExportEvent>,
) -> Result<(Vec<MoveStep>, CopyStats), String> {
    let mut steps = Vec::new();
    let mut stats = CopyStats::default();
    let originals = recovery.join("original");
    let replacements = recovery.join("replacement");
    let renames = recovery.join("rename");
    for dir in [&originals, &replacements, &renames] {
        fs::create_dir(dir).map_err(|err| err.to_string())?;
    }
    let mut rename_steps = Vec::new();
    let mut mapped = HashSet::new();
    let mut paths: Vec<_> = plan
        .path_matches
        .iter()
        .filter(|path| *path != root)
        .collect();
    paths.sort_by(|a, b| {
        b.components()
            .count()
            .cmp(&a.components().count())
            .then_with(|| a.cmp(b))
    });
    for (index, path) in paths.into_iter().enumerate() {
        check_cancelled(cancel)?;
        check_path(root, path, false)?;
        let leaf = path.file_name().ok_or("Missing filename in preview.")?;
        let changed = scanner::name_change(leaf, &plan.options).0;
        validate_component(&changed)?;
        let destination = path.with_file_name(changed);
        if destination == *path {
            continue;
        }
        register_mapped(&mut mapped, &destination)?;
        match fs::symlink_metadata(&destination) {
            Ok(meta)
                if !is_reparse_point(&meta)
                    && destination.canonicalize().is_ok_and(|p| p == *path) => {}
            Ok(_) => {
                return Err(format!(
                    "Rename target already exists: {}. Preview a different replacement.",
                    destination.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Could not inspect {}: {error}",
                    destination.display()
                ));
            }
        }
        let transit = renames.join(index.to_string());
        rename_steps.push(MoveStep::new(path.clone(), transit.clone()));
        rename_steps.push(MoveStep::new(transit, destination));
        stats.renamed_paths += 1;
    }

    for (index, (source, expected)) in plan.files.iter().enumerate() {
        check_cancelled(cancel)?;
        let metadata = check_path(root, source, false)?;
        let relative = source.strip_prefix(root).map_err(|err| err.to_string())?;
        let original = read_expected(source, expected)?;
        let (updated, count) = scanner::apply_file_rules(source, &original, &plan.options)?;
        if count != expected.match_count {
            return Err(format!("The preview for {} is stale.", source.display()));
        }
        if updated == original {
            continue;
        }
        let saved = originals.join(relative);
        let parent = saved.parent().ok_or("Missing backup path.")?;
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        let replacement = replacements.join(index.to_string());
        write_new_file(&replacement, &updated, relative)?;
        finish_file_copy(source, &replacement, &metadata, relative)?;
        let mut step = MoveStep::new(source.clone(), saved);
        step.original = Some(expected.clone());
        steps.push(step);
        steps.push(MoveStep::new(replacement, source.clone()));
        stats.changed_files += 1;
        stats.bytes_copied = stats.bytes_copied.saturating_add(updated.len() as u64);
        report_progress(&mut stats, sender, true);
    }
    steps.extend(rename_steps);
    if plan.git_config.mode != GitMode::LeaveUntouched {
        let root_git = root.join(".git");
        if root_git.exists() {
            steps.push(MoveStep::new(root_git, recovery.join("git-original")));
        }
    }
    if steps.is_empty() && plan.git_config.mode == GitMode::LeaveUntouched {
        return Err("No changes to apply in this folder.".to_owned());
    }
    let mut manifest =
        File::create(recovery.join("recovery.json")).map_err(|err| err.to_string())?;
    serde_json::to_writer_pretty(&mut manifest, &steps).map_err(|err| err.to_string())?;
    manifest.sync_all().map_err(|err| err.to_string())?;
    Ok((steps, stats))
}

fn read_expected(path: &Path, expected: &PlannedFile) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    open_source_file(path)
        .and_then(|file| {
            file.take(expected.content_length.saturating_add(1))
                .read_to_end(&mut bytes)
        })
        .map_err(|err| format!("Could not read {}: {err}", path.display()))?;
    if bytes.len() as u64 != expected.content_length
        || scanner::content_fingerprint(&bytes) != expected.content_fingerprint
    {
        return Err(format!(
            "{} changed after preview. Run Preview Changes again.",
            path.display()
        ));
    }
    Ok(bytes)
}

fn check_path(root: &Path, path: &Path, must_be_folder: bool) -> Result<Metadata, String> {
    let info = fs::symlink_metadata(path)
        .map_err(|err| format!("Could not check {}: {err}", path.display()))?;
    if is_reparse_point(&info)
        || !(info.is_dir() || (!must_be_folder && info.is_file()))
        || !path.starts_with(root)
        || path.canonicalize().ok().as_deref() != Some(path)
    {
        return Err(format!(
            "{} changed location or is not a regular file or folder.",
            path.display()
        ));
    }
    Ok(info)
}

fn commit(
    root: &Path,
    recovery: &Path,
    steps: &[MoveStep],
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut completed = 0;
    let result = (|| {
        for step in steps {
            check_cancelled(cancel)?;
            let is_git_dir_move =
                step.from.file_name() == Some(std::ffi::OsStr::new(".git")) && step.from.is_dir();
            if step.from.starts_with(root) && !is_git_dir_move {
                check_path(root, &step.from, false)?;
            }
            if step.to.starts_with(root) {
                let parent = step.to.parent().ok_or("Missing destination parent.")?;
                check_path(root, parent, true)?;
            }
            if is_git_dir_move {
                crate::git_rebrand::clear_readonly_recursive(&step.from);
            }
            rename_no_replace(&step.from, &step.to).map_err(|err| {
                format!(
                    "Could not move {} to {}: {err}",
                    step.from.display(),
                    step.to.display()
                )
            })?;
            completed += 1;
            if let Some(expected) = &step.original {
                read_expected(&step.to, expected)?;
            }
        }
        Ok::<(), String>(())
    })();
    if let Err(error) = result {
        for step in steps[..completed].iter().rev() {
            if let Err(rollback) = rename_no_replace(&step.to, &step.from) {
                return Err(format!(
                    "{error} Automatic recovery stopped at {}: {rollback}. Backup and recovery plan: {}",
                    step.from.display(),
                    recovery.display()
                ));
            }
        }
        return Err(cleanup_staging(
            recovery,
            format!("{error} The operation was rolled back."),
        ));
    }
    Ok(())
}

pub(super) fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
        let wide = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect::<Vec<_>>()
        };
        let (source, destination) = (wide(from), wide(to));
        // Both buffers are NUL-terminated and live through the call. No replace flag is set.
        if unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        match fs::symlink_metadata(to) {
            Ok(_) => Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::rename(from, to),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
#[test]
fn restore_moves_back_only_changed_files_and_keeps_updated_version() {
    let parent = std::env::temp_dir().join(format!(
        "m7scan-restore-{}-{}",
        std::process::id(),
        STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&parent).unwrap();
    let parent = parent.canonicalize().unwrap();
    let root = parent.join("Source");
    let recovery = parent.join(".m7scan-recovery-test");
    let source = root.join("changed.txt");
    let backup = recovery.join("original/changed.txt");
    let staged = recovery.join("replacement/0");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::create_dir_all(backup.parent().unwrap()).unwrap();
    fs::create_dir_all(staged.parent().unwrap()).unwrap();
    fs::write(&source, b"new bytes").unwrap();
    fs::write(&backup, b"old bytes").unwrap();
    let steps = [
        MoveStep::new(source.clone(), backup.clone()),
        MoveStep::new(staged.clone(), source.clone()),
    ];
    serde_json::to_writer(
        File::create(recovery.join("recovery.json")).unwrap(),
        &steps,
    )
    .unwrap();

    assert_eq!(restore_in_same_folder(&recovery).unwrap(), 2);
    assert_eq!(fs::read(&source).unwrap(), b"old bytes");
    assert_eq!(fs::read(&staged).unwrap(), b"new bytes");
    assert!(recovery.join("restored.json").exists());
    assert!(restore_in_same_folder(&recovery).is_err());
    fs::remove_dir_all(parent).unwrap();
}

#[cfg(test)]
#[test]
fn failed_commit_restores_completed_moves() {
    let folder = std::env::temp_dir().join(format!(
        "m7scan-rollback-{}-{}",
        std::process::id(),
        STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    let source = folder.join("Source");
    let recovery = folder.join("Recovery");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&recovery).unwrap();
    let original = source.join("original.txt");
    let occupied = source.join("occupied.txt");
    fs::write(&original, b"old").unwrap();
    fs::write(&occupied, b"existing").unwrap();
    let moved = recovery.join("saved.txt");
    let steps = [
        MoveStep::new(original.clone(), moved.clone()),
        MoveStep::new(moved, occupied.clone()),
    ];
    assert!(commit(&source, &recovery, &steps, &AtomicBool::new(false)).is_err());
    assert_eq!(fs::read(&original).unwrap(), b"old");
    assert_eq!(fs::read(&occupied).unwrap(), b"existing");
    assert!(!recovery.exists());
    fs::remove_dir_all(folder).unwrap();
}
