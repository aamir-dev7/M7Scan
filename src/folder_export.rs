use crate::{
    git_rebrand::{self, GitConfig, GitMode, GitRebrandOutcome, GitRuleSet},
    scanner::{self, ScanOptions, ScanSummary},
};
use crossbeam_channel::Sender;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, Metadata, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

mod in_place;
pub use in_place::{apply_in_same_folder, restore_in_same_folder};

static STAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const COPY_BUFFER_SIZE: usize = 128 * 1024;
const PROGRESS_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug)]
struct PlannedFile {
    content_length: u64,
    content_fingerprint: u64,
    match_count: usize,
}

#[derive(Clone, Debug)]
pub struct FolderExportPlan {
    inputs: Vec<PathBuf>,
    options: ScanOptions,
    git_config: GitConfig,
    files: BTreeMap<PathBuf, PlannedFile>,
    path_matches: HashSet<PathBuf>,
    match_count: usize,
    path_match_count: usize,
}

impl FolderExportPlan {
    #[cfg(test)]
    pub fn from_summary(summary: &ScanSummary, options: ScanOptions) -> Result<Self, String> {
        Self::from_summary_with_git(summary, options, GitConfig::default())
    }

    pub fn from_summary_with_git(
        summary: &ScanSummary,
        options: ScanOptions,
        git_config: GitConfig,
    ) -> Result<Self, String> {
        if summary.cancelled {
            return Err(
                "The preview scan was cancelled. Run Preview Changes again before exporting."
                    .to_owned(),
            );
        }
        if summary.match_count == 0
            && summary.path_match_count == 0
            && git_config.mode == GitMode::LeaveUntouched
        {
            return Err(
                "No text or file/folder name matches were found, and no Git rebrand action is selected."
                    .to_owned(),
            );
        }
        let files = summary
            .matched_files
            .iter()
            .map(|matched| {
                (
                    matched.full_path.clone(),
                    PlannedFile {
                        content_length: matched.content_length,
                        content_fingerprint: matched.content_fingerprint,
                        match_count: matched.match_count,
                    },
                )
            })
            .collect();
        let path_matches = summary.matched_paths.iter().cloned().collect();
        Ok(Self {
            inputs: summary.inputs.clone(),
            options,
            git_config,
            files,
            path_matches,
            match_count: summary.match_count,
            path_match_count: summary.path_match_count,
        })
    }

    pub fn git_config(&self) -> &GitConfig {
        &self.git_config
    }

    pub fn git_rules(&self) -> GitRuleSet {
        GitRuleSet {
            pairs: self
                .options
                .rules()
                .map(|(f, r)| (f.to_owned(), r.to_owned()))
                .collect(),
            case_sensitive: self.options.case_sensitive,
            preserve_case: self.options.preserve_case,
            whole_word: self.options.whole_word,
        }
    }

    pub fn match_count(&self) -> usize {
        self.match_count
    }
    pub fn changed_file_count(&self) -> usize {
        self.files.len()
    }
    pub fn path_match_count(&self) -> usize {
        self.path_match_count
    }
    pub fn inputs_for_dialog(&self) -> &[PathBuf] {
        &self.inputs
    }
    pub fn options(&self) -> &ScanOptions {
        &self.options
    }
    pub fn suggested_name(&self) -> String {
        self.single_folder()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "M7Scan-Export".to_owned())
    }

    pub fn single_folder(&self) -> Option<&Path> {
        match self.inputs.as_slice() {
            [root] if root.is_dir() && root.file_name().is_some() => Some(root),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FolderExportProgress {
    pub files_copied: usize,
    pub bytes_copied: u64,
    pub changed_files: usize,
    pub renamed_paths: usize,
    pub skipped_entries: usize,
}

#[derive(Clone, Debug)]
pub struct FolderExportResult {
    pub output_path: PathBuf,
    pub recovery_path: Option<PathBuf>,
    pub files_copied: usize,
    pub bytes_copied: u64,
    pub changed_files: usize,
    pub renamed_paths: usize,
    pub skipped_entries: usize,
    pub match_count: usize,
    pub git_outcome: Option<GitRebrandOutcome>,
}

pub enum FolderExportEvent {
    Progress(FolderExportProgress),
    Finished(Result<FolderExportResult, String>),
}

#[derive(Default)]
struct CopyStats {
    files_copied: usize,
    bytes_copied: u64,
    changed_files: usize,
    renamed_paths: usize,
    skipped_entries: usize,
    last_reported_bytes: u64,
}

struct DirectoryFrame {
    source: PathBuf,
    relative: PathBuf,
    destination: PathBuf,
    entries: fs::ReadDir,
    modified: Option<SystemTime>,
}

pub fn export_folder(
    plan: FolderExportPlan,
    destination_parent: PathBuf,
    cancel: Arc<AtomicBool>,
    sender: Sender<FolderExportEvent>,
) {
    let result = export_inner(&plan, &destination_parent, &cancel, &sender);
    let _ = sender.send(FolderExportEvent::Finished(result));
}

fn export_inner(
    plan: &FolderExportPlan,
    destination_parent: &Path,
    cancel: &AtomicBool,
    sender: &Sender<FolderExportEvent>,
) -> Result<FolderExportResult, String> {
    let inputs = plan
        .inputs
        .iter()
        .map(|input| {
            let metadata = fs::symlink_metadata(input)
                .map_err(|e| format!("Could not reopen {}: {e}", input.display()))?;
            if is_reparse_point(&metadata) {
                return Err(format!(
                    "{} became a filesystem link after preview.",
                    input.display()
                ));
            }
            let resolved = input
                .canonicalize()
                .map_err(|e| format!("Could not reopen {}: {e}", input.display()))?;
            if resolved != *input {
                return Err(format!(
                    "{} changed location after preview.",
                    input.display()
                ));
            }
            Ok(resolved)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let destination_parent = destination_parent
        .canonicalize()
        .map_err(|e| format!("Could not open export location: {e}"))?;
    if !destination_parent.is_dir() {
        return Err("Choose an existing export folder.".to_owned());
    }
    for input in &inputs {
        if input.is_dir() && destination_parent.starts_with(input) {
            return Err(format!(
                "Export location is inside {}. Choose a folder outside the source.",
                input.display()
            ));
        }
        if input == &destination_parent {
            return Err(
                "Choose a destination separate from the selected file or folder.".to_owned(),
            );
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Export cancelled. Source files are unchanged.".to_owned());
    }
    let output_name = plan.suggested_name();
    validate_component(std::ffi::OsStr::new(&output_name))?;
    let output_path = if plan.single_folder().is_some() {
        let path = destination_parent.join(&output_name);
        if fs::symlink_metadata(&path).is_ok() {
            return Err(format!(
                "{} already exists. Choose a different parent folder to keep the exact name.",
                path.display()
            ));
        }
        path
    } else {
        unique_output_path(&destination_parent, &output_name)?
    };
    let staging = create_staging_directory(&destination_parent)?;
    let mut stats = CopyStats::default();
    let mut pending_matches: HashSet<PathBuf> = plan
        .files
        .keys()
        .chain(&plan.path_matches)
        .cloned()
        .collect();
    let mut mapped_paths = HashSet::new();
    let copy_result = (|| {
        let single_dir = inputs.len() == 1 && inputs[0].is_dir();
        for input in &inputs {
            check_cancelled(cancel)?;
            if input.is_dir() {
                pending_matches.remove(input);
                let dest_root = if single_dir {
                    PathBuf::new()
                } else {
                    let source_name = input.file_name().unwrap_or_default();
                    let dest_name = source_name.to_os_string();
                    validate_component(&dest_name)?;
                    let path = PathBuf::from(dest_name);
                    register_mapped(&mut mapped_paths, &path)?;
                    fs::create_dir(staging.join(&path))
                        .map_err(|e| format!("Could not create {}: {e}", path.display()))?;
                    path
                };
                copy_tree(
                    plan,
                    input,
                    &dest_root,
                    &staging,
                    cancel,
                    sender,
                    &mut stats,
                    &mut pending_matches,
                    &mut mapped_paths,
                )?;
            } else if input.is_file() {
                let source_name = input.file_name().unwrap_or_default();
                let relative = PathBuf::from(source_name);
                let dest_name = if plan.path_matches.contains(input) {
                    scanner::name_change(source_name, &plan.options).0
                } else {
                    source_name.to_os_string()
                };
                validate_component(&dest_name)?;
                let dest_rel = PathBuf::from(dest_name);
                if relative.file_name() != dest_rel.file_name() {
                    stats.renamed_paths += 1;
                }
                register_mapped(&mut mapped_paths, &dest_rel)?;
                let metadata = fs::symlink_metadata(input)
                    .map_err(|e| format!("Could not inspect {}: {e}", input.display()))?;
                copy_file(
                    plan,
                    input,
                    &relative,
                    &staging.join(&dest_rel),
                    &metadata,
                    cancel,
                    sender,
                    &mut stats,
                    &mut pending_matches,
                )?;
            } else {
                return Err(format!(
                    "{} is no longer a file or folder.",
                    input.display()
                ));
            }
        }
        if !pending_matches.is_empty() {
            return Err("A file or folder listed in the preview changed or disappeared. Preview again before exporting.".to_owned());
        }
        Ok(())
    })();
    if let Err(error) = copy_result {
        return Err(cleanup_staging(&staging, error));
    }
    let mut git_outcome = None;
    if plan.single_folder().is_some() && plan.git_config.mode != GitMode::LeaveUntouched {
        check_cancelled(cancel).map_err(|error| cleanup_staging(&staging, error))?;
        git_outcome =
            git_rebrand::apply_git_rebrand(&staging, &plan.git_config, &plan.git_rules(), cancel)
                .map_err(|error| cleanup_staging(&staging, error))?;
    }
    check_cancelled(cancel).map_err(|error| cleanup_staging(&staging, error))?;
    in_place::rename_no_replace(&staging, &output_path).map_err(|error| {
        cleanup_staging(
            &staging,
            format!("Could not finish the new folder: {error}"),
        )
    })?;
    Ok(FolderExportResult {
        output_path,
        recovery_path: None,
        files_copied: stats.files_copied,
        bytes_copied: stats.bytes_copied,
        changed_files: stats.changed_files,
        renamed_paths: stats.renamed_paths,
        skipped_entries: stats.skipped_entries,
        match_count: plan.match_count,
        git_outcome,
    })
}

#[allow(clippy::too_many_arguments)] // Shared export context stays explicit at filesystem boundaries.
fn copy_tree(
    plan: &FolderExportPlan,
    root: &Path,
    destination_root: &Path,
    staging: &Path,
    cancel: &AtomicBool,
    sender: &Sender<FolderExportEvent>,
    stats: &mut CopyStats,
    pending_matches: &mut HashSet<PathBuf>,
    mapped_paths: &mut HashSet<String>,
) -> Result<(), String> {
    let root_metadata = fs::symlink_metadata(root)
        .map_err(|e| format!("Could not inspect {}: {e}", root.display()))?;
    if is_reparse_point(&root_metadata) {
        stats.skipped_entries += 1;
        return Ok(());
    }
    let root_modified = root_metadata.modified().ok();
    ensure_inside_root(root, root)?;
    let mut stack = vec![DirectoryFrame {
        source: root.to_path_buf(),
        relative: PathBuf::new(),
        destination: destination_root.to_path_buf(),
        entries: fs::read_dir(root)
            .map_err(|e| format!("Could not list {}: {e}", root.display()))?,
        modified: root_modified,
    }];
    while !stack.is_empty() {
        check_cancelled(cancel)?;
        let next = stack
            .last_mut()
            .expect("directory stack is not empty")
            .entries
            .next();
        let Some(next) = next else {
            let frame = stack.pop().expect("directory frame exists");
            let after = fs::symlink_metadata(&frame.source)
                .map_err(|e| format!("Could not verify {}: {e}", frame.source.display()))?;
            if is_reparse_point(&after) || after.modified().ok() != frame.modified {
                return Err(format!(
                    "Folder {} changed during export. No partial output was kept.",
                    frame.relative.display()
                ));
            }
            continue;
        };
        let entry = next.map_err(|e| format!("Could not read a folder entry: {e}"))?;
        let parent_destination = stack
            .last()
            .expect("directory frame exists")
            .destination
            .clone();
        let source_path = entry.path();
        let source_rel = source_path
            .strip_prefix(root)
            .unwrap_or(&source_path)
            .to_path_buf();
        let file_name = entry.file_name();
        if plan.git_config.mode == GitMode::FreshInit
            && stack.len() == 1
            && file_name == std::ffi::OsStr::new(".git")
        {
            pending_matches.retain(|p| !p.starts_with(&source_path));
            continue;
        }
        let metadata = fs::symlink_metadata(&source_path)
            .map_err(|e| format!("Could not inspect {}: {e}", source_rel.display()))?;
        if is_reparse_point(&metadata) {
            stats.skipped_entries += 1;
            report_progress(stats, sender, true);
            continue;
        }
        ensure_inside_root(&source_path, root)?;
        let should_rename = plan.path_matches.contains(&source_path);
        let dest_component = if should_rename {
            scanner::name_change(&file_name, &plan.options).0
        } else {
            file_name.clone()
        };
        validate_component(&dest_component)?;
        let dest_rel = parent_destination.join(&dest_component);
        if should_rename && dest_component != file_name {
            stats.renamed_paths = stats.renamed_paths.saturating_add(1);
        }
        register_mapped(mapped_paths, &dest_rel)?;
        if metadata.is_dir() {
            fs::create_dir(staging.join(&dest_rel))
                .map_err(|e| format!("Could not create {}: {e}", dest_rel.display()))?;
            pending_matches.remove(&source_path);
            let entries = fs::read_dir(&source_path)
                .map_err(|e| format!("Could not list {}: {e}", source_rel.display()))?;
            stack.push(DirectoryFrame {
                source: source_path,
                relative: source_rel,
                destination: dest_rel,
                entries,
                modified: metadata.modified().ok(),
            });
        } else if metadata.is_file() {
            copy_file(
                plan,
                &source_path,
                &source_rel,
                &staging.join(&dest_rel),
                &metadata,
                cancel,
                sender,
                stats,
                pending_matches,
            )?;
        } else {
            stats.skipped_entries += 1;
        }
    }
    let root_after = fs::symlink_metadata(root)
        .map_err(|e| format!("Could not verify {}: {e}", root.display()))?;
    if root_after.modified().ok() != root_modified {
        return Err("A selected folder changed during export. Preview again.".to_owned());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // Shared export context stays explicit at filesystem boundaries.
fn copy_file(
    plan: &FolderExportPlan,
    source: &Path,
    relative: &Path,
    destination: &Path,
    metadata: &Metadata,
    cancel: &AtomicBool,
    sender: &Sender<FolderExportEvent>,
    stats: &mut CopyStats,
    pending_matches: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    check_cancelled(cancel)?;
    if let Some(planned) = plan.files.get(source) {
        if metadata.len() != planned.content_length {
            return Err(format!(
                "{} changed after preview. Preview it again.",
                relative.display()
            ));
        }
        let mut original = Vec::new();
        open_source_file(source)
            .and_then(|file| {
                file.take(planned.content_length.saturating_add(1))
                    .read_to_end(&mut original)
            })
            .map_err(|e| format!("Could not read {}: {e}", relative.display()))?;
        if original.len() as u64 != planned.content_length
            || scanner::content_fingerprint(&original) != planned.content_fingerprint
        {
            return Err(format!(
                "{} changed after preview. Preview it again.",
                relative.display()
            ));
        }
        let (replaced, count) = scanner::apply_file_rules(source, &original, &plan.options)
            .map_err(|e| format!("Could not replace content in {}: {e}", relative.display()))?;
        if count != planned.match_count {
            return Err(format!(
                "The preview for {} changed. Preview again.",
                relative.display()
            ));
        }
        write_new_file(destination, &replaced, relative)?;
        finish_file_copy(source, destination, metadata, relative)?;
        pending_matches.remove(source);
        stats.files_copied += 1;
        stats.bytes_copied = stats.bytes_copied.saturating_add(replaced.len() as u64);
        stats.changed_files += 1;
        report_progress(stats, sender, true);
        return Ok(());
    }
    let modified_before = metadata.modified().ok();
    let mut input = open_source_file(source)
        .map_err(|e| format!("Could not open {}: {e}", relative.display()))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|e| format!("Could not create {}: {e}", relative.display()))?;
    let mut buffer = [0u8; COPY_BUFFER_SIZE];
    let mut file_bytes = 0u64;
    loop {
        check_cancelled(cancel)?;
        let count = input
            .read(&mut buffer)
            .map_err(|e| format!("Could not copy {}: {e}", relative.display()))?;
        if count == 0 {
            break;
        }
        output
            .write_all(&buffer[..count])
            .map_err(|e| format!("Could not write {}: {e}", relative.display()))?;
        file_bytes = file_bytes.saturating_add(count as u64);
        stats.bytes_copied = stats.bytes_copied.saturating_add(count as u64);
        report_progress(stats, sender, false);
    }
    output
        .flush()
        .map_err(|e| format!("Could not finish {}: {e}", relative.display()))?;
    let after = fs::metadata(source)
        .map_err(|e| format!("Could not verify {}: {e}", relative.display()))?;
    if file_bytes != metadata.len()
        || after.len() != metadata.len()
        || after.modified().ok() != modified_before
    {
        return Err(format!(
            "{} changed during export. No partial output was kept.",
            relative.display()
        ));
    }
    finish_file_copy(source, destination, metadata, relative)?;
    pending_matches.remove(source);
    stats.files_copied += 1;
    report_progress(stats, sender, true);
    Ok(())
}

fn write_new_file(destination: &Path, contents: &[u8], relative: &Path) -> Result<(), String> {
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|e| format!("Could not create {}: {e}", relative.display()))?;
    output
        .write_all(contents)
        .map_err(|e| format!("Could not write {}: {e}", relative.display()))?;
    output
        .sync_all()
        .map_err(|e| format!("Could not finish {}: {e}", relative.display()))
}

pub(crate) fn open_source_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_reparse_point(&metadata) {
        return Err(std::io::Error::other("Source is no longer a regular file"));
    }
    Ok(file)
}

fn finish_file_copy(
    source: &Path,
    destination: &Path,
    metadata: &Metadata,
    relative: &Path,
) -> Result<(), String> {
    #[cfg(windows)]
    copy_zone_identifier(source, destination).map_err(|e| {
        format!(
            "Could not preserve Windows download information for {}: {e}",
            relative.display()
        )
    })?;
    #[cfg(not(windows))]
    let _ = source;
    fs::set_permissions(destination, metadata.permissions()).map_err(|e| {
        format!(
            "Could not preserve permissions for {}: {e}",
            relative.display()
        )
    })
}

#[cfg(windows)]
fn copy_zone_identifier(source: &Path, destination: &Path) -> std::io::Result<()> {
    fn stream(path: &Path) -> std::ffi::OsString {
        let mut path = path.as_os_str().to_os_string();
        path.push(":Zone.Identifier");
        path
    }
    let input = match File::open(stream(source)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    const MAX_ZONE_BYTES: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    input.take(MAX_ZONE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ZONE_BYTES {
        return Err(std::io::Error::other(
            "Zone.Identifier exceeds the copy limit",
        ));
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(stream(destination))?
        .write_all(&bytes)
}

fn register_mapped(paths: &mut HashSet<String>, relative: &Path) -> Result<(), String> {
    let normalized = relative.to_string_lossy().replace('\\', "/").to_lowercase();
    if !paths.insert(normalized.clone()) {
        return Err(format!(
            "Two names become the same export path after replacement: {normalized}. Change the replacement or filters."
        ));
    }
    Ok(())
}

fn validate_component(component: &std::ffi::OsStr) -> Result<(), String> {
    let name = component.to_string_lossy();
    if name.is_empty()
        || name.encode_utf16().count() > 255
        || name == "."
        || name == ".."
        || name.ends_with(' ')
        || name.ends_with('.')
        || name.chars().any(|ch| {
            matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || ch.is_control()
        })
    {
        return Err(format!(
            "'{name}' is not a valid Windows file or folder name after replacement."
        ));
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM¹"
            | "COM²"
            | "COM³"
            | "LPT¹"
            | "LPT²"
            | "LPT³"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err(format!(
            "'{name}' is a reserved Windows file or folder name."
        ));
    }
    Ok(())
}

fn ensure_inside_root(path: &Path, root: &Path) -> Result<(), String> {
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("Could not verify {}: {e}", path.display()))?;
    if !canonical.starts_with(root) {
        return Err(format!(
            "{} resolves outside the selected source; export stopped.",
            path.display()
        ));
    }
    Ok(())
}

fn unique_output_path(parent: &Path, name: &str) -> Result<PathBuf, String> {
    for suffix in 1..=10_000usize {
        let name = if suffix == 1 {
            name.to_owned()
        } else {
            format!("{name}-{suffix}")
        };
        let candidate = parent.join(&name);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err("Could not find a free name for the new export folder.".to_owned())
}

fn create_staging_directory(parent: &Path) -> Result<PathBuf, String> {
    create_work_directory(parent, ".m7scan-export", ".tmp")
}

fn create_work_directory(parent: &Path, prefix: &str, suffix: &str) -> Result<PathBuf, String> {
    for _ in 0..128 {
        let ticks = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            "{prefix}-{}-{ticks}-{sequence}{suffix}",
            std::process::id()
        ));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("Could not prepare export folder: {error}")),
        }
    }
    Err("Could not create a unique temporary export folder.".to_owned())
}

fn cleanup_staging(path: &Path, error: String) -> String {
    crate::git_rebrand::clear_readonly_recursive(path);
    match fs::remove_dir_all(path) {
        Ok(()) => error,
        Err(cleanup_error) if cleanup_error.kind() == std::io::ErrorKind::NotFound => error,
        Err(cleanup_error) => format!(
            "{error} Temporary files remain in {}: {cleanup_error}",
            path.display()
        ),
    }
}

fn check_cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Export cancelled. Source files are unchanged.".to_owned())
    } else {
        Ok(())
    }
}

fn report_progress(stats: &mut CopyStats, sender: &Sender<FolderExportEvent>, force: bool) {
    if force || stats.bytes_copied.saturating_sub(stats.last_reported_bytes) >= PROGRESS_BYTES {
        stats.last_reported_bytes = stats.bytes_copied;
        let _ = sender.send(FolderExportEvent::Progress(FolderExportProgress {
            files_copied: stats.files_copied,
            bytes_copied: stats.bytes_copied,
            changed_files: stats.changed_files,
            renamed_paths: stats.renamed_paths,
            skipped_entries: stats.skipped_entries,
        }));
    }
}

#[cfg(windows)]
fn is_reparse_point(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}
