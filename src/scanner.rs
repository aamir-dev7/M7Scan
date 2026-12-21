use crate::brand_rules;
use crossbeam_channel::Sender;
use flate2::{Compression, GzBuilder, GzHeader, bufread::MultiGzDecoder};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const URL_PREFIXES: [&str; 6] = ["https://", "http://", "wss://", "ws://", "ftp://", "git@"];
const BATCH_SIZE: usize = 384;
const MAX_PREVIEW_EXAMPLES: usize = 40;
const MAX_GZIP_TEXT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BINARY_PROBE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipCategory {
    BinaryExecutable,
    ImageOrAsset,
    Document,
    Archive,
    Symlink,
    TooLarge,
    SignedOffice,
    Encoding,
    LicenseProtected,
    PermissionOrIo,
    Other,
}

impl SkipCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::BinaryExecutable => "Binary / Executable",
            Self::ImageOrAsset => "Image / Icon / Media",
            Self::Document => "Document / PDF",
            Self::Archive => "Archive",
            Self::Symlink => "Symlink / Reparse point",
            Self::TooLarge => "Exceeds size limit",
            Self::SignedOffice => "Signed Office file",
            Self::Encoding => "Encoding / Binary content",
            Self::LicenseProtected => "Protected license file",
            Self::PermissionOrIo => "Read / Permission error",
            Self::Other => "Other",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ScanProgress {
    pub visited: usize,
    pub text_scanned: usize,
    pub matches: usize,
    pub bytes_read: u64,
}

#[derive(Clone, Debug)]
pub struct PreviewExample {
    pub path: String,
    pub before: String,
    pub after: String,
    pub occurrences: usize,
    pub matched_terms: Vec<String>,
    pub replacement_terms: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct MatchedFile {
    pub full_path: PathBuf,
    pub content_length: u64,
    pub content_fingerprint: u64,
    pub match_count: usize,
}

#[derive(Clone, Debug)]
pub struct SkippedRecord {
    pub path: String,
    pub reason: String,
    pub category: SkipCategory,
    pub contains_find_term: bool,
    pub is_branding_asset: bool,
}

#[derive(Clone, Debug)]
pub struct ScanSummary {
    pub inputs: Vec<PathBuf>,
    pub matched_files: Vec<MatchedFile>,
    pub matched_paths: Vec<PathBuf>,
    pub files_visited: usize,
    pub text_scanned: usize,
    pub total_bytes: u64,
    pub match_count: usize,
    pub path_match_count: usize,
    pub path_match_examples: Vec<String>,
    pub skipped_count: usize,
    pub skipped_examples: Vec<SkippedRecord>,
    pub examples: Vec<PreviewExample>,
    pub elapsed: Duration,
    pub cancelled: bool,
}

pub enum ScanEvent {
    Progress(ScanProgress),
    Finished(Result<ScanSummary, String>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanOptions {
    pub find: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub preserve_case: bool,
    pub whole_word: bool,
    pub include_urls: bool,
    pub skip_git: bool,
    pub respect_ignore: bool,
    pub protect_license_files: bool,
    pub detect_binary_leftovers: bool,
    pub max_file_size_mib: u64,
    pub include_folders: Vec<String>,
    pub exclude_folders: Vec<String>,
    pub include_extensions: Vec<String>,
    pub exclude_extensions: Vec<String>,
    pub excluded_paths: BTreeSet<PathBuf>,
    pub skip_names: bool,
    pub skip_contents: bool,
    pub protected_links: LinkProtection,
    pub additional_rules: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkProtection {
    pub http: bool,
    pub https: bool,
    pub other: bool,
}

impl LinkProtection {
    const ALL: Self = Self {
        http: true,
        https: true,
        other: true,
    };
    const NONE: Self = Self {
        http: false,
        https: false,
        other: false,
    };
    fn protects(self, prefix: &str) -> bool {
        match prefix {
            "" => false,
            "http://" => self.http,
            "https://" => self.https,
            _ => self.other,
        }
    }
    fn any(self) -> bool {
        self.http || self.https || self.other
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct MatchPolicy {
    case_sensitive: bool,
    preserve_case: bool,
    whole_word: bool,
    links: LinkProtection,
}

impl ScanOptions {
    fn links(&self) -> LinkProtection {
        if self.include_urls {
            self.protected_links
        } else {
            LinkProtection::ALL
        }
    }

    fn policy(&self) -> MatchPolicy {
        MatchPolicy {
            case_sensitive: self.case_sensitive,
            preserve_case: self.preserve_case,
            whole_word: self.whole_word,
            links: self.links(),
        }
    }

    pub fn rules(&self) -> impl Iterator<Item = (&str, &str)> {
        std::iter::once((self.find.as_str(), self.replace.as_str()))
            .chain(
                self.additional_rules
                    .iter()
                    .map(|(find, replace)| (find.as_str(), replace.as_str())),
            )
            .filter(|(find, _)| !find.is_empty())
    }
}

#[derive(Clone)]
struct Candidate {
    root: PathBuf,
    full_path: PathBuf,
    relative_path: PathBuf,
    size: u64,
}

struct FileScan {
    matched: Option<MatchedFile>,
    example: Option<PreviewExample>,
    skipped: Option<SkippedRecord>,
    bytes_read: u64,
    scanned: bool,
}

#[derive(Clone)]
struct FolderRules {
    include: Vec<String>,
    exclude: Vec<String>,
    include_globs: GlobSet,
    exclude_globs: GlobSet,
}

impl FolderRules {
    fn new(include: &[String], exclude: &[String]) -> Result<Self, String> {
        Ok(Self {
            include: clean_patterns(include),
            exclude: clean_patterns(exclude),
            include_globs: make_glob_set(include)?,
            exclude_globs: make_glob_set(exclude)?,
        })
    }

    fn allows(&self, relative: &Path, is_directory: bool) -> bool {
        let folder_path = if is_directory {
            relative
        } else {
            relative.parent().unwrap_or_else(|| Path::new(""))
        };
        if folder_matches(&self.exclude, &self.exclude_globs, folder_path) {
            return false;
        }
        if !self.include.is_empty()
            && !folder_matches(&self.include, &self.include_globs, folder_path)
        {
            return false;
        }
        true
    }

    fn excludes_directory(&self, relative: &Path) -> bool {
        folder_matches(&self.exclude, &self.exclude_globs, relative)
    }
}

pub fn scan_inputs(
    inputs: Vec<PathBuf>,
    options: ScanOptions,
    cancel: Arc<AtomicBool>,
    sender: Sender<ScanEvent>,
) -> Result<ScanSummary, String> {
    let started = Instant::now();
    if options.rules().next().is_none() {
        return Err("Write the text you want to find first.".to_owned());
    }
    let roots = normalize_inputs(inputs)?;
    if roots.is_empty() {
        return Err("Add at least one folder or file.".to_owned());
    }
    let folder_rules = Arc::new(FolderRules::new(
        &options.include_folders,
        &options.exclude_folders,
    )?);
    let include_extensions = normalize_extensions(&options.include_extensions);
    let exclude_extensions = normalize_extensions(&options.exclude_extensions);
    let max_file_size = options
        .max_file_size_mib
        .clamp(1, 512)
        .saturating_mul(1024 * 1024);
    let worker_count = std::thread::available_parallelism()
        .map(|count| count.get().saturating_sub(1).clamp(1, 8))
        .unwrap_or(2);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(worker_count)
        .build()
        .map_err(|error| format!("Could not start file workers: {error}"))?;

    let mut matched_files = Vec::new();
    let mut matched_paths = Vec::new();
    let mut examples = Vec::new();
    let mut skipped_examples = Vec::new();
    let mut skipped_count = 0usize;
    let mut bytes_read_total = 0u64;
    let mut files_visited = 0usize;
    let mut text_scanned = 0usize;
    let mut match_count = 0usize;
    let mut path_match_count = 0usize;
    let mut entries_visited = 0usize;

    let excluded = Arc::new(options.excluded_paths.clone());
    for root in &roots {
        if excluded.contains(root) {
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if root.is_file() {
            let metadata = fs::metadata(root)
                .map_err(|error| format!("Could not inspect {}: {error}", root.display()))?;
            if options.protect_license_files && is_license_file(root) {
                skipped_count = skipped_count.saturating_add(1);
                push_skip(
                    &mut skipped_examples,
                    root.display().to_string(),
                    "License/attribution file protected from modification".to_owned(),
                    SkipCategory::LicenseProtected,
                    false,
                    false,
                );
                continue;
            }
            let relative_path = root.file_name().map(PathBuf::from).unwrap_or_default();
            let path_hits = name_change(relative_path.file_name().unwrap_or_default(), &options).1;
            path_match_count = path_match_count.saturating_add(path_hits);
            if path_hits > 0 {
                matched_paths.push(root.clone());
            }
            entries_visited += 1;
            let extension = extension_name(root);
            if options.skip_contents
                || !extension_allowed(&extension, &include_extensions, &exclude_extensions)
            {
                report_progress(
                    &sender,
                    entries_visited,
                    text_scanned,
                    match_count,
                    bytes_read_total,
                );
                continue;
            }
            let candidate = Candidate {
                root: root.clone(),
                full_path: root.clone(),
                relative_path,
                size: metadata.len(),
            };
            let (mut batch_matched, mut batch_examples, batch_skipped, scanned, found, bytes) =
                scan_batch(
                    &[candidate],
                    &options,
                    max_file_size,
                    &include_extensions,
                    &exclude_extensions,
                    &folder_rules,
                    &pool,
                );
            files_visited += 1;
            text_scanned += scanned;
            match_count += found;
            bytes_read_total = bytes_read_total.saturating_add(bytes);
            matched_files.append(&mut batch_matched);
            examples.append(&mut batch_examples);
            accumulate_skips(&mut skipped_examples, &mut skipped_count, batch_skipped);
            report_progress(
                &sender,
                entries_visited,
                text_scanned,
                match_count,
                bytes_read_total,
            );
            continue;
        }

        let root_for_filter = root.clone();
        let rules_for_filter = Arc::clone(&folder_rules);
        let skip_git = options.skip_git;
        let respect_ignore = options.respect_ignore;
        let excluded_for_walk = Arc::clone(&excluded);
        let filter_skips = Arc::new(Mutex::new(Vec::<SkippedRecord>::new()));
        let filter_skips_clone = Arc::clone(&filter_skips);
        let mut builder = WalkBuilder::new(root);
        builder
            .hidden(false)
            .git_ignore(respect_ignore)
            .ignore(respect_ignore)
            .git_exclude(respect_ignore)
            .parents(respect_ignore)
            .git_global(false)
            .follow_links(false)
            .threads(1)
            .filter_entry(move |entry| {
                if excluded_for_walk.contains(entry.path()) {
                    return false;
                }
                if fs::symlink_metadata(entry.path()).is_ok_and(|meta| is_reparse_point(&meta)) {
                    let rel = entry
                        .path()
                        .strip_prefix(&root_for_filter)
                        .unwrap_or(entry.path());
                    if let Ok(mut list) = filter_skips_clone.lock() {
                        list.push(SkippedRecord {
                            path: rel.display().to_string(),
                            reason: "Symbolic link or Windows reparse point skipped for safety"
                                .to_owned(),
                            category: SkipCategory::Symlink,
                            contains_find_term: false,
                            is_branding_asset: false,
                        });
                    }
                    return false;
                }
                let name = entry.file_name();
                let name_lossy = name.to_string_lossy();
                if name == OsStr::new(".m7scan_undo")
                    || name_lossy.starts_with(".m7scan-recovery-")
                    || (skip_git && name == OsStr::new(".git"))
                {
                    return false;
                }
                if entry.path() == root_for_filter {
                    return true;
                }
                let relative = entry
                    .path()
                    .strip_prefix(&root_for_filter)
                    .unwrap_or(entry.path());
                let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
                !(is_dir && rules_for_filter.excludes_directory(relative))
            });

        let mut batch = Vec::with_capacity(BATCH_SIZE);
        for item in builder.build() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            entries_visited = entries_visited.saturating_add(1);
            if entries_visited.is_multiple_of(512) {
                report_progress(
                    &sender,
                    entries_visited,
                    text_scanned,
                    match_count,
                    bytes_read_total,
                );
            }
            let entry = match item {
                Ok(entry) => entry,
                Err(error) => {
                    skipped_count = skipped_count.saturating_add(1);
                    push_skip(
                        &mut skipped_examples,
                        format!("{}", root.display()),
                        format!("Could not read a folder entry: {error}"),
                        SkipCategory::PermissionOrIo,
                        false,
                        false,
                    );
                    continue;
                }
            };
            let path = entry.path();
            if path == root {
                continue;
            }
            let relative = path.strip_prefix(root).unwrap_or(path).to_path_buf();
            let metadata = match fs::symlink_metadata(path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    skipped_count = skipped_count.saturating_add(1);
                    push_skip(
                        &mut skipped_examples,
                        relative.display().to_string(),
                        error.to_string(),
                        SkipCategory::PermissionOrIo,
                        false,
                        false,
                    );
                    continue;
                }
            };
            if is_reparse_point(&metadata) {
                skipped_count = skipped_count.saturating_add(1);
                push_skip(
                    &mut skipped_examples,
                    relative.display().to_string(),
                    "Symbolic link or Windows reparse point skipped for safety".to_owned(),
                    SkipCategory::Symlink,
                    false,
                    false,
                );
                continue;
            }
            if metadata.is_file() && options.protect_license_files && is_license_file(path) {
                skipped_count = skipped_count.saturating_add(1);
                push_skip(
                    &mut skipped_examples,
                    relative.display().to_string(),
                    "License/attribution file protected from modification".to_owned(),
                    SkipCategory::LicenseProtected,
                    false,
                    false,
                );
                continue;
            }
            let leaf = path.file_name().unwrap_or_default().to_string_lossy();
            if folder_rules.allows(&relative, metadata.is_dir()) {
                let path_hits = name_change(OsStr::new(leaf.as_ref()), &options).1;
                path_match_count = path_match_count.saturating_add(path_hits);
                if path_hits > 0 {
                    matched_paths.push(path.to_path_buf());
                }
            }
            if !metadata.is_file() {
                continue;
            }
            let extension = extension_name(path);
            let content_allowed = !options.skip_contents
                && folder_rules.allows(&relative, false)
                && extension_allowed(&extension, &include_extensions, &exclude_extensions);
            if !content_allowed {
                continue;
            }
            files_visited = files_visited.saturating_add(1);
            batch.push(Candidate {
                root: root.clone(),
                full_path: path.to_path_buf(),
                relative_path: relative,
                size: metadata.len(),
            });
            if batch.len() >= BATCH_SIZE {
                let (mut found_files, found_examples, skips, scanned, found, bytes) = scan_batch(
                    &batch,
                    &options,
                    max_file_size,
                    &include_extensions,
                    &exclude_extensions,
                    &folder_rules,
                    &pool,
                );
                text_scanned += scanned;
                match_count += found;
                bytes_read_total = bytes_read_total.saturating_add(bytes);
                matched_files.append(&mut found_files);
                if examples.len() < MAX_PREVIEW_EXAMPLES {
                    examples.extend(
                        found_examples
                            .into_iter()
                            .take(MAX_PREVIEW_EXAMPLES - examples.len()),
                    );
                }
                accumulate_skips(&mut skipped_examples, &mut skipped_count, skips);
                batch.clear();
                report_progress(
                    &sender,
                    entries_visited,
                    text_scanned,
                    match_count,
                    bytes_read_total,
                );
            }
        }
        if !batch.is_empty() {
            let (mut found_files, found_examples, skips, scanned, found, bytes) = scan_batch(
                &batch,
                &options,
                max_file_size,
                &include_extensions,
                &exclude_extensions,
                &folder_rules,
                &pool,
            );
            text_scanned += scanned;
            match_count += found;
            bytes_read_total = bytes_read_total.saturating_add(bytes);
            matched_files.append(&mut found_files);
            if examples.len() < MAX_PREVIEW_EXAMPLES {
                examples.extend(
                    found_examples
                        .into_iter()
                        .take(MAX_PREVIEW_EXAMPLES - examples.len()),
                );
            }
            accumulate_skips(&mut skipped_examples, &mut skipped_count, skips);
        }
        if let Ok(mut recorded) = filter_skips.lock() {
            let drained = std::mem::take(&mut *recorded);
            accumulate_skips(&mut skipped_examples, &mut skipped_count, drained);
        }
        report_progress(
            &sender,
            entries_visited,
            text_scanned,
            match_count,
            bytes_read_total,
        );
    }

    matched_files.sort_by(|a, b| a.full_path.cmp(&b.full_path));
    matched_paths.sort();
    matched_paths.dedup();
    let path_match_examples = matched_paths
        .iter()
        .take(MAX_PREVIEW_EXAMPLES)
        .map(|path| path.display().to_string())
        .collect();
    let summary = ScanSummary {
        inputs: roots,
        matched_files,
        matched_paths,
        files_visited,
        text_scanned,
        total_bytes: bytes_read_total,
        match_count,
        path_match_count,
        path_match_examples,
        skipped_count,
        skipped_examples,
        examples,
        elapsed: started.elapsed(),
        cancelled: cancel.load(Ordering::Relaxed),
    };
    Ok(summary)
}

pub fn normalize_inputs(inputs: Vec<PathBuf>) -> Result<Vec<PathBuf>, String> {
    let mut canonical = inputs
        .into_iter()
        .map(|path| {
            let info = fs::symlink_metadata(&path)
                .map_err(|e| format!("Could not inspect {}: {e}", path.display()))?;
            if is_reparse_point(&info) {
                return Err(format!(
                    "Select the real folder or file instead of the link at {}",
                    path.display()
                ));
            }
            path.canonicalize()
                .map_err(|error| format!("Could not open {}: {error}", path.display()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    canonical.sort();
    canonical.dedup();
    let mut roots: Vec<PathBuf> = Vec::new();
    for path in canonical {
        if roots.iter().any(|root| path.starts_with(root)) {
            continue;
        }
        roots.push(path);
    }
    Ok(roots)
}

fn scan_batch(
    candidates: &[Candidate],
    options: &ScanOptions,
    max_file_size: u64,
    include_extensions: &[String],
    exclude_extensions: &[String],
    folder_rules: &FolderRules,
    pool: &rayon::ThreadPool,
) -> (
    Vec<MatchedFile>,
    Vec<PreviewExample>,
    Vec<SkippedRecord>,
    usize,
    usize,
    u64,
) {
    let (small, large): (Vec<_>, Vec<_>) = candidates.iter().partition(|candidate| {
        candidate.size <= 16 * 1024 * 1024
            && !is_gzip(&candidate.full_path)
            && !is_archive(&candidate.full_path)
    });
    let mut outputs: Vec<FileScan> = pool.install(|| {
        small
            .par_iter()
            .map(|candidate| {
                scan_file(
                    candidate,
                    options,
                    max_file_size,
                    include_extensions,
                    exclude_extensions,
                    folder_rules,
                )
            })
            .collect()
    });
    for candidate in large {
        outputs.push(scan_file(
            candidate,
            options,
            max_file_size,
            include_extensions,
            exclude_extensions,
            folder_rules,
        ));
    }
    let mut matched = Vec::new();
    let mut examples = Vec::new();
    let mut skipped = Vec::new();
    let mut text_scanned = 0usize;
    let mut match_count = 0usize;
    let mut bytes_read = 0u64;
    for output in outputs {
        text_scanned += usize::from(output.scanned);
        bytes_read = bytes_read.saturating_add(output.bytes_read);
        if let Some(file) = output.matched {
            match_count = match_count.saturating_add(file.match_count);
            matched.push(file);
        }
        if let Some(example) = output.example {
            examples.push(example);
        }
        if let Some(record) = output.skipped {
            skipped.push(record);
        }
    }
    (
        matched,
        examples,
        skipped,
        text_scanned,
        match_count,
        bytes_read,
    )
}

fn scan_file(
    candidate: &Candidate,
    options: &ScanOptions,
    max_file_size: u64,
    include_extensions: &[String],
    exclude_extensions: &[String],
    folder_rules: &FolderRules,
) -> FileScan {
    let display = candidate.full_path.display().to_string();
    let branding_asset = is_branding_asset_path(&candidate.full_path, options);
    if candidate.size > max_file_size {
        return FileScan::skipped_categorized(
            &candidate.full_path,
            display,
            format!(
                "File is larger than the {mib} MiB scan limit",
                mib = max_file_size / (1024 * 1024)
            ),
            SkipCategory::TooLarge,
            false,
            branding_asset,
        );
    }
    let metadata = match fs::symlink_metadata(&candidate.full_path) {
        Ok(metadata) if metadata.is_file() && !is_reparse_point(&metadata) => metadata,
        _ => {
            return FileScan::skipped_categorized(
                &candidate.full_path,
                display,
                "File changed type or could not be read".to_owned(),
                SkipCategory::PermissionOrIo,
                false,
                branding_asset,
            );
        }
    };
    let resolved = match candidate.full_path.canonicalize() {
        Ok(resolved) if resolved.starts_with(&candidate.root) => resolved,
        _ => {
            return FileScan::skipped_categorized(
                &candidate.full_path,
                display,
                "Path now resolves outside its selected folder".to_owned(),
                SkipCategory::Symlink,
                false,
                branding_asset,
            );
        }
    };
    let mut file = match crate::folder_export::open_source_file(&resolved) {
        Ok(file) => file,
        Err(_) => {
            return FileScan::skipped_categorized(
                &candidate.full_path,
                display,
                "File could not be opened".to_owned(),
                SkipCategory::PermissionOrIo,
                false,
                branding_asset,
            );
        }
    };
    let is_supported_container = is_ooxml(&candidate.full_path)
        || is_gzip(&candidate.full_path)
        || is_archive(&candidate.full_path);
    let mut bytes = Vec::with_capacity(metadata.len().min(max_file_size) as usize);
    let mut prefix = vec![0u8; 8192.min(max_file_size as usize)];
    let prefix_len = match file.read(&mut prefix) {
        Ok(length) => length,
        Err(_) => {
            return FileScan::skipped_categorized(
                &candidate.full_path,
                display,
                "File could not be read".to_owned(),
                SkipCategory::PermissionOrIo,
                false,
                branding_asset,
            );
        }
    };
    prefix.truncate(prefix_len);
    if !is_supported_container && !looks_like_text(&prefix) {
        let mut contains_find_term = false;
        if options.detect_binary_leftovers {
            let mut probe = prefix.clone();
            let remain = MAX_BINARY_PROBE_BYTES.saturating_sub(prefix_len as u64);
            let _ = file.take(remain).read_to_end(&mut probe);
            contains_find_term = binary_contains_any_term(&probe, options);
        }
        let reason = if contains_find_term {
            "Binary or unsupported encoding; read-only scan found matching text inside (left unchanged)"
                .to_owned()
        } else {
            "Binary or unsupported text encoding; copied unchanged".to_owned()
        };
        let category = classify_skip_category(&candidate.full_path, &reason);
        return FileScan {
            skipped: Some(SkippedRecord {
                path: display,
                reason,
                category,
                contains_find_term,
                is_branding_asset: branding_asset,
            }),
            bytes_read: prefix_len as u64,
            ..FileScan::empty()
        };
    }
    bytes.extend_from_slice(&prefix);
    let read_result = file
        .take(
            max_file_size
                .saturating_sub(prefix_len as u64)
                .saturating_add(1),
        )
        .read_to_end(&mut bytes);
    if read_result.is_err() {
        return FileScan::skipped_categorized(
            &candidate.full_path,
            display,
            "File could not be read completely".to_owned(),
            SkipCategory::PermissionOrIo,
            false,
            branding_asset,
        );
    }
    if bytes.len() as u64 > max_file_size {
        return FileScan::skipped_categorized(
            &candidate.full_path,
            display,
            "File grew beyond the scan limit".to_owned(),
            SkipCategory::TooLarge,
            false,
            branding_asset,
        );
    }
    let extension = extension_name(&candidate.full_path);
    if (!candidate.root.is_file() && !folder_rules.allows(&candidate.relative_path, false))
        || !extension_allowed(&extension, include_extensions, exclude_extensions)
    {
        return FileScan::empty();
    }
    let fingerprint = content_fingerprint(&bytes);
    match file_match_count(&candidate.full_path, &bytes, options) {
        Ok(count) => {
            let example = if count > 0 {
                preview_example(&candidate.full_path, &bytes, options, count)
            } else {
                None
            };
            let matched = (count > 0).then(|| MatchedFile {
                full_path: candidate.full_path.clone(),
                content_length: bytes.len() as u64,
                content_fingerprint: fingerprint,
                match_count: count,
            });
            FileScan {
                matched,
                example,
                skipped: None,
                bytes_read: bytes.len() as u64,
                scanned: true,
            }
        }
        Err(reason) => {
            let category = classify_skip_category(&candidate.full_path, &reason);
            let contains_find_term = options.detect_binary_leftovers
                && !is_supported_container
                && binary_contains_any_term(
                    &bytes[..bytes.len().min(MAX_BINARY_PROBE_BYTES as usize)],
                    options,
                );
            FileScan {
                skipped: Some(SkippedRecord {
                    path: display,
                    reason,
                    category,
                    contains_find_term,
                    is_branding_asset: branding_asset,
                }),
                bytes_read: bytes.len() as u64,
                ..FileScan::empty()
            }
        }
    }
}

impl FileScan {
    fn empty() -> Self {
        Self {
            matched: None,
            example: None,
            skipped: None,
            bytes_read: 0,
            scanned: false,
        }
    }

    fn skipped_categorized(
        _path: &Path,
        display: String,
        reason: String,
        category: SkipCategory,
        contains_find_term: bool,
        is_branding_asset: bool,
    ) -> Self {
        Self {
            skipped: Some(SkippedRecord {
                path: display,
                reason,
                category,
                contains_find_term,
                is_branding_asset,
            }),
            ..Self::empty()
        }
    }
}

fn preview_example(
    path: &Path,
    bytes: &[u8],
    options: &ScanOptions,
    _occurrences: usize,
) -> Option<PreviewExample> {
    if is_archive(path) {
        return archive_preview(path, bytes, options);
    }
    if is_ooxml(path) {
        let (before, after, line_count, matched_terms, replacement_terms) =
            office_preview(bytes, options)?;
        return Some(PreviewExample {
            path: path.display().to_string(),
            before: shorten(&xml_unescape_basic(&before), 220),
            after: shorten(&xml_unescape_basic(&after), 220),
            occurrences: line_count,
            matched_terms,
            replacement_terms,
        });
    }
    let expanded;
    let text_bytes = if is_gzip(path) {
        (expanded, _) = read_gzip_text(path, bytes).ok()?;
        &expanded
    } else {
        bytes
    };
    let (text, _) = decode_text(text_bytes).ok()?;
    let (before, after, count, matched_terms, replacement_terms) =
        find_line_preview(&text, options)?;
    Some(PreviewExample {
        path: path.display().to_string(),
        before: shorten(&before, 220),
        after: shorten(&after, 220),
        occurrences: count,
        matched_terms,
        replacement_terms,
    })
}

type PreviewMatch = (String, String, usize, Vec<String>, Vec<String>);

fn find_line_preview(text: &str, options: &ScanOptions) -> Option<PreviewMatch> {
    let policy = options.policy();
    text.lines().find_map(|line| {
        let mut output = line.to_owned();
        let mut count = 0;
        let mut matched_terms = Vec::new();
        let mut replacement_terms = Vec::new();
        for (find, replace) in options.rules() {
            let (next, found, m_terms, r_terms) =
                replace_line_detailed(&output, find, replace, policy);
            output = next;
            count += found;
            matched_terms.extend(m_terms);
            replacement_terms.extend(r_terms);
        }
        (count > 0).then_some((
            line.to_owned(),
            output,
            count,
            matched_terms,
            replacement_terms,
        ))
    })
}

fn archive_preview(path: &Path, bytes: &[u8], options: &ScanOptions) -> Option<PreviewExample> {
    if bytes.len() as u64 > MAX_ARCHIVE_BYTES {
        return None;
    }
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let probe = |entry_name: &str, payload: &[u8]| -> Option<PreviewExample> {
        let (text, _) = decode_text(payload).ok()?;
        let (before, after, count, matched_terms, replacement_terms) =
            find_line_preview(&text, options)?;
        Some(PreviewExample {
            path: format!("{} :: {}", path.display(), entry_name),
            before: shorten(&before, 220),
            after: shorten(&after, 220),
            occurrences: count,
            matched_terms,
            replacement_terms,
        })
    };
    if name.ends_with(".zip") {
        let mut archive = open_checked_zip(std::io::Cursor::new(bytes)).ok()?;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).ok()?;
            if entry.encrypted() || entry.is_symlink() || !entry.is_file() {
                continue;
            }
            let entry_name = entry.name().ok()?.into_owned();
            let mut payload = Vec::new();
            if read_zip_payload(&mut entry, &mut payload).is_ok()
                && let Some(example) = probe(&entry_name, &payload)
            {
                return Some(example);
            }
        }
        return None;
    }
    let tar_owned;
    let tar_bytes = if name.ends_with(".tar") {
        bytes
    } else {
        tar_owned = expand_gzip(bytes).ok()?.0;
        &tar_owned
    };
    let mut archive = tar::Archive::new(tar_bytes);
    for entry in archive.entries().ok()? {
        let mut entry = entry.ok()?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let entry_name = entry.path().ok()?.display().to_string();
        let mut payload = Vec::new();
        if (&mut entry)
            .take(MAX_ARCHIVE_BYTES + 1)
            .read_to_end(&mut payload)
            .is_ok()
            && payload.len() as u64 <= MAX_ARCHIVE_BYTES
            && let Some(example) = probe(&entry_name, &payload)
        {
            return Some(example);
        }
    }
    None
}

fn office_preview(bytes: &[u8], options: &ScanOptions) -> Option<PreviewMatch> {
    use std::io::Cursor;
    let policy = options.policy();
    let mut archive = open_checked_zip(Cursor::new(bytes)).ok()?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).ok()?;
        if entry.encrypted() || entry.is_symlink() || entry.enclosed_name().is_none() {
            continue;
        }
        let name = entry.name().ok()?.to_ascii_lowercase();
        if !(name.ends_with(".xml") || name.ends_with(".rels")) {
            continue;
        }
        let mut contents = Vec::new();
        read_zip_payload(&mut entry, &mut contents).ok()?;
        let Ok(xml) = String::from_utf8(contents) else {
            continue;
        };
        let mut cursor = 0usize;
        while let Some(relative_start) = xml[cursor..].find('<') {
            let start = cursor + relative_start;
            let before = &xml[cursor..start];
            let (after, count, m_terms, r_terms) = apply_xml_text_rules(before, options, policy);
            if count > 0 {
                return Some((before.to_owned(), after, count, m_terms, r_terms));
            }
            let end = start + xml_tag_end(&xml[start..])?;
            if policy.links != LinkProtection::ALL {
                let tag = &xml[start..end];
                let mut cur_tag = tag.to_owned();
                let mut total = 0usize;
                let mut m_all = Vec::new();
                let mut r_all = Vec::new();
                for (find, replace) in options.rules() {
                    let (next, hits) = replace_link_attributes(&cur_tag, find, replace, policy);
                    if hits > 0 {
                        m_all.push(find.to_owned());
                        r_all.push(replace.to_owned());
                        cur_tag = next;
                        total += hits;
                    }
                }
                if total > 0 {
                    return Some((tag.to_owned(), cur_tag, total, m_all, r_all));
                }
            }
            cursor = end;
        }
        let before = &xml[cursor..];
        let (after, count, m_terms, r_terms) = apply_xml_text_rules(before, options, policy);
        if count > 0 {
            return Some((before.to_owned(), after, count, m_terms, r_terms));
        }
    }
    None
}

fn apply_xml_text_rules(
    text: &str,
    options: &ScanOptions,
    policy: MatchPolicy,
) -> (String, usize, Vec<String>, Vec<String>) {
    let mut current = text.to_owned();
    let mut count = 0usize;
    let mut m_all = Vec::new();
    let mut r_all = Vec::new();
    for (find, replace) in options.rules() {
        let escaped = xml_escape_text(replace);
        let (next, hits, m_terms, r_terms) =
            replace_line_detailed(&current, find, &escaped, policy);
        if hits > 0 {
            current = next;
            count += hits;
            m_all.extend(m_terms);
            r_all.extend(r_terms);
        }
    }
    (current, count, m_all, r_all)
}

fn xml_unescape_basic(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn shorten(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let result: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{result}…")
    } else {
        result
    }
}

#[derive(Clone, Copy)]
enum TextEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Utf16LeNoBom,
    Utf16BeNoBom,
    SingleByte,
}

fn decode_text(bytes: &[u8]) -> Result<(String, TextEncoding), String> {
    if bytes.starts_with(b"%PDF-") {
        return Err("PDF content; copied unchanged".to_owned());
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8(bytes[3..].to_vec())
            .map(|text| (text, TextEncoding::Utf8Bom))
            .map_err(|_| "Invalid UTF-8 after byte-order mark".to_owned());
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], true).map(|text| (text, TextEncoding::Utf16Le));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], false).map(|text| (text, TextEncoding::Utf16Be));
    }
    if bytes.contains(&0) {
        let Some(little_endian) = guess_bomless_utf16(bytes) else {
            return Err("Binary file; copied unchanged".to_owned());
        };
        let text = decode_utf16(bytes, little_endian)?;
        if !utf16_text_is_plausible(&text) {
            return Err("Binary file; copied unchanged".to_owned());
        }
        let encoding = if little_endian {
            TextEncoding::Utf16LeNoBom
        } else {
            TextEncoding::Utf16BeNoBom
        };
        return Ok((text, encoding));
    }
    match String::from_utf8(bytes.to_vec()) {
        Ok(text) => {
            let controls = text
                .chars()
                .filter(|ch| ch.is_control() && !matches!(*ch, '\n' | '\r' | '\t'))
                .count();
            if controls > text.chars().count().saturating_div(100).max(2) {
                return Err("Content looks binary; copied unchanged".to_owned());
            }
            Ok((text, TextEncoding::Utf8))
        }
        Err(_) if bytes_look_like_single_byte_text(bytes) => {
            let text = bytes.iter().map(|byte| char::from(*byte)).collect();
            Ok((text, TextEncoding::SingleByte))
        }
        Err(_) => Err("Unsupported or binary encoding; copied unchanged".to_owned()),
    }
}

fn looks_like_text(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF])
        || bytes.starts_with(&[0xFF, 0xFE])
        || bytes.starts_with(&[0xFE, 0xFF])
    {
        return true;
    }
    if bytes.contains(&0) {
        return guess_bomless_utf16(bytes).is_some();
    }
    bytes_look_like_single_byte_text(bytes)
}

fn bytes_look_like_single_byte_text(bytes: &[u8]) -> bool {
    let controls = bytes
        .iter()
        .filter(|byte| **byte < 0x20 && !matches!(**byte, b'\t' | b'\n' | b'\r' | 0x0C))
        .count();
    controls <= bytes.len().saturating_div(100).max(2)
}

fn guess_bomless_utf16(bytes: &[u8]) -> Option<bool> {
    if bytes.len() < 8 || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let even_zeroes = bytes.iter().step_by(2).filter(|byte| **byte == 0).count();
    let odd_zeroes = bytes
        .iter()
        .skip(1)
        .step_by(2)
        .filter(|byte| **byte == 0)
        .count();
    let units = bytes.len() / 2;
    if odd_zeroes >= units / 3 && even_zeroes <= units / 12 {
        Some(true)
    } else if even_zeroes >= units / 3 && odd_zeroes <= units / 12 {
        Some(false)
    } else {
        None
    }
}

fn utf16_text_is_plausible(text: &str) -> bool {
    let controls = text
        .chars()
        .filter(|ch| ch.is_control() && !matches!(*ch, '\n' | '\r' | '\t' | '\u{000C}'))
        .count();
    controls <= text.chars().count().saturating_div(100).max(2)
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> Result<String, String> {
    if !bytes.len().is_multiple_of(2) {
        return Err("UTF-16 file has an incomplete code unit".to_owned());
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| {
            if little_endian {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }
        })
        .collect();
    String::from_utf16(&units).map_err(|_| "Invalid UTF-16 surrogate sequence".to_owned())
}

fn replace_file_bytes(
    path: &Path,
    bytes: &[u8],
    find: &str,
    replace: &str,
    policy: MatchPolicy,
) -> Result<(Vec<u8>, usize), String> {
    if is_ooxml(path) {
        return replace_ooxml(bytes, find, replace, policy);
    }
    if is_archive(path) {
        return replace_archive(path, bytes, find, replace, policy);
    }
    if is_gzip(path) {
        let (expanded, header) = read_gzip_text(path, bytes)?;
        let (replaced, count) = replace_content_bytes(&expanded, find, replace, policy)?;
        if count == 0 {
            return Ok((bytes.to_vec(), 0));
        }
        return Ok((write_gzip_text(&replaced, &header)?, count));
    }
    replace_content_bytes(bytes, find, replace, policy)
}

pub fn apply_file_rules(
    path: &Path,
    bytes: &[u8],
    options: &ScanOptions,
) -> Result<(Vec<u8>, usize), String> {
    let mut current = std::borrow::Cow::Borrowed(bytes);
    let mut count = 0;
    let policy = options.policy();
    for (find, replace) in options.rules() {
        let (changed, found) = replace_file_bytes(path, &current, find, replace, policy)?;
        if found != 0 {
            current = std::borrow::Cow::Owned(changed);
        }
        count += found;
    }
    Ok((current.into_owned(), count))
}

fn file_match_count(path: &Path, bytes: &[u8], options: &ScanOptions) -> Result<usize, String> {
    if options.additional_rules.is_empty() {
        count_file_matches(
            path,
            bytes,
            &options.find,
            &options.replace,
            options.policy(),
        )
    } else {
        apply_file_rules(path, bytes, options).map(|(_, count)| count)
    }
}

fn count_file_matches(
    path: &Path,
    bytes: &[u8],
    find: &str,
    replace: &str,
    policy: MatchPolicy,
) -> Result<usize, String> {
    if is_ooxml(path) {
        return count_ooxml(bytes, find, policy);
    }
    if is_archive(path) {
        return count_archive_matches(path, bytes, find, replace, policy);
    }
    let expanded;
    let text_bytes = if is_gzip(path) {
        (expanded, _) = read_gzip_text(path, bytes)?;
        &expanded
    } else {
        bytes
    };
    let (text, encoding) = decode_text(text_bytes)?;
    let count: usize = text
        .lines()
        .map(|line| count_line(line, find, policy))
        .sum();
    if count > 0
        && matches!(encoding, TextEncoding::SingleByte)
        && (!find.is_ascii() || !replace.is_ascii())
    {
        return Err(
            "Unidentified single-byte encoding supports ASCII find and replace only; copied unchanged"
                .to_owned(),
        );
    }
    Ok(count)
}

fn count_archive_matches(
    path: &Path,
    bytes: &[u8],
    find: &str,
    replace: &str,
    policy: MatchPolicy,
) -> Result<usize, String> {
    if bytes.len() as u64 > MAX_ARCHIVE_BYTES {
        return Err("Archive exceeds the 64 MiB compressed scan limit".into());
    }
    let count_payload = |payload: &[u8]| -> usize {
        let Ok((text, encoding)) = decode_text(payload) else {
            return 0;
        };
        if matches!(encoding, TextEncoding::SingleByte) && (!find.is_ascii() || !replace.is_ascii())
        {
            return 0;
        }
        text.lines()
            .map(|line| count_line(line, find, policy))
            .sum()
    };
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if name.ends_with(".zip") {
        let mut archive = open_checked_zip(std::io::Cursor::new(bytes))
            .map_err(|e| format!("ZIP skipped: {e}"))?;
        let mut total_bytes = 0u64;
        let mut count = 0usize;
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|e| format!("ZIP skipped: {e}"))?;
            if entry.encrypted() || entry.is_symlink() || entry.enclosed_name().is_none() {
                return Err("ZIP skipped: encrypted, linked, or unsafe entry".into());
            }
            total_bytes = total_bytes.saturating_add(entry.size());
            if total_bytes > MAX_ARCHIVE_BYTES {
                return Err("ZIP skipped: entries expand beyond 64 MiB".into());
            }
            if entry.is_file() {
                let mut payload = Vec::new();
                read_zip_payload(&mut entry, &mut payload)
                    .map_err(|e| format!("ZIP skipped: {e}"))?;
                count = count.saturating_add(count_payload(&payload));
            }
        }
        return Ok(count);
    }
    let tar_owned;
    let tar_bytes = if name.ends_with(".tar") {
        bytes
    } else {
        tar_owned = expand_gzip(bytes)?.0;
        &tar_owned
    };
    let mut archive = tar::Archive::new(tar_bytes);
    let mut count = 0usize;
    for entry in archive.entries().map_err(|e| format!("TAR skipped: {e}"))? {
        let mut entry = entry.map_err(|e| format!("TAR skipped: {e}"))?;
        let entry_path = entry
            .path()
            .map_err(|e| format!("TAR skipped: {e}"))?
            .into_owned();
        if entry_path.components().any(|part| {
            !matches!(
                part,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        }) {
            return Err("TAR skipped: unsafe entry path".into());
        }
        let header = entry.header();
        if !(header.entry_type().is_file() || header.entry_type().is_dir())
            || entry
                .pax_extensions()
                .map_err(|e| format!("TAR skipped: {e}"))?
                .is_some()
        {
            return Err("TAR skipped: TAR contains a link, special entry, or PAX metadata".into());
        }
        let mut payload = Vec::new();
        (&mut entry)
            .take(MAX_ARCHIVE_BYTES + 1)
            .read_to_end(&mut payload)
            .map_err(|e| format!("TAR skipped: {e}"))?;
        if payload.len() as u64 > MAX_ARCHIVE_BYTES {
            return Err("TAR skipped: entry expands beyond 64 MiB".into());
        }
        count = count.saturating_add(count_payload(&payload));
    }
    Ok(count)
}

fn is_gzip(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gz"))
}

fn is_archive(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    name.ends_with(".zip")
        || name.ends_with(".tar")
        || name.ends_with(".tgz")
        || name.ends_with(".tar.gz")
}

fn replace_archive(
    path: &Path,
    bytes: &[u8],
    find: &str,
    replace: &str,
    policy: MatchPolicy,
) -> Result<(Vec<u8>, usize), String> {
    if bytes.len() as u64 > MAX_ARCHIVE_BYTES {
        return Err("Archive exceeds the 64 MiB compressed scan limit".into());
    }
    let edit = |payload: &[u8]| {
        replace_content_bytes(payload, find, replace, policy)
            .ok()
            .filter(|(_, count)| *count > 0)
    };
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if name.ends_with(".zip") {
        return replace_zip_archive(bytes, edit).map_err(|e| format!("ZIP skipped: {e}"));
    }
    if name.ends_with(".tar") {
        return replace_tar_archive(bytes, edit).map_err(|e| format!("TAR skipped: {e}"));
    }
    let (tar_bytes, header) = expand_gzip(bytes)?;
    let (changed, count) =
        replace_tar_archive(&tar_bytes, edit).map_err(|e| format!("TAR skipped: {e}"))?;
    if count == 0 {
        return Ok((bytes.to_vec(), 0));
    }
    Ok((write_gzip_text(&changed, &header)?, count))
}

fn replace_zip_archive(
    bytes: &[u8],
    edit: impl Fn(&[u8]) -> Option<(Vec<u8>, usize)>,
) -> Result<(Vec<u8>, usize), String> {
    use std::io::Cursor;
    use zip::{ZipWriter, write::SimpleFileOptions};
    let mut archive = open_checked_zip(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .set_raw_comment(archive.comment().into())
        .map_err(|e| e.to_string())?;
    let mut total_bytes = 0u64;
    let mut count = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|e| e.to_string())?;
        if entry.encrypted() || entry.is_symlink() || entry.enclosed_name().is_none() {
            return Err("encrypted, linked, or unsafe entry".into());
        }
        total_bytes = total_bytes.saturating_add(entry.size());
        if total_bytes > MAX_ARCHIVE_BYTES {
            return Err("entries expand beyond 64 MiB".into());
        }
        let mut payload = Vec::new();
        if entry.is_file() {
            read_zip_payload(&mut entry, &mut payload).map_err(|e| e.to_string())?;
        }
        if let Some((changed, hits)) = edit(&payload) {
            let options = SimpleFileOptions::default()
                .compression_method(entry.compression())
                .last_modified_time(entry.last_modified().unwrap_or_default())
                .unix_permissions(entry.unix_mode().unwrap_or(0o644) & 0o777);
            writer
                .start_file(entry.name().map_err(|e| e.to_string())?, options)
                .map_err(|e| e.to_string())?;
            writer.write_all(&changed).map_err(|e| e.to_string())?;
            count += hits;
        } else {
            drop(entry);
            let entry = archive.by_index_raw(index).map_err(|e| e.to_string())?;
            writer.raw_copy_file(entry).map_err(|e| e.to_string())?;
        }
    }
    if count == 0 {
        return Ok((bytes.to_vec(), 0));
    }
    Ok((
        writer.finish().map_err(|e| e.to_string())?.into_inner(),
        count,
    ))
}

fn open_checked_zip<R: Read + std::io::Seek>(
    reader: R,
) -> zip::result::ZipResult<zip::ZipArchive<R>> {
    let mut archive = zip::ZipArchive::new(reader)?;
    archive.validate_header_consistency()?;
    Ok(archive)
}

fn read_zip_payload<R: Read>(
    entry: &mut zip::read::ZipFile<'_, R>,
    output: &mut Vec<u8>,
) -> std::io::Result<()> {
    const MAX_ZIP_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
    let expected = entry.size();
    if expected > MAX_ZIP_ENTRY_BYTES {
        return Err(std::io::Error::other(
            "ZIP entry exceeds the 64 MiB per-entry limit",
        ));
    }
    (&mut *entry).take(expected + 1).read_to_end(output)?;
    if (output.len() as u64) != expected {
        return Err(std::io::Error::other(
            "Entry size does not match the ZIP header",
        ));
    }
    Ok(())
}

fn replace_tar_archive(
    bytes: &[u8],
    edit: impl Fn(&[u8]) -> Option<(Vec<u8>, usize)>,
) -> Result<(Vec<u8>, usize), String> {
    let mut archive = tar::Archive::new(bytes);
    let mut writer = tar::Builder::new(Vec::new());
    let mut count = 0;
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let name = entry.path().map_err(|e| e.to_string())?.into_owned();
        if name.components().any(|part| {
            !matches!(
                part,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        }) {
            return Err("unsafe entry path".into());
        }
        let mut header = entry.header().clone();
        if !(header.entry_type().is_file() || header.entry_type().is_dir())
            || entry.pax_extensions().map_err(|e| e.to_string())?.is_some()
        {
            return Err("TAR contains a link, special entry, or PAX metadata".into());
        }
        let mut payload = Vec::new();
        (&mut entry)
            .take(MAX_ARCHIVE_BYTES + 1)
            .read_to_end(&mut payload)
            .map_err(|e| e.to_string())?;
        if payload.len() as u64 > MAX_ARCHIVE_BYTES {
            return Err("entry expands beyond 64 MiB".into());
        }
        if let Some((changed, hits)) = edit(&payload) {
            payload = changed;
            count += hits;
        }
        header.set_size(payload.len() as u64);
        writer
            .append_data(&mut header, &name, payload.as_slice())
            .map_err(|e| e.to_string())?;
    }
    if count == 0 {
        return Ok((bytes.to_vec(), 0));
    }
    Ok((writer.into_inner().map_err(|e| e.to_string())?, count))
}

fn read_gzip_text(path: &Path, bytes: &[u8]) -> Result<(Vec<u8>, GzHeader), String> {
    let is_tar = path
        .file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|stem| stem.to_ascii_lowercase().ends_with(".tar"));
    if is_tar {
        return Err("This gzip contains a TAR archive; copied unchanged".to_owned());
    }
    let (expanded, header) = expand_gzip(bytes)?;
    if expanded.get(257..262) == Some(b"ustar") {
        return Err("This gzip contains a TAR archive; copied unchanged".to_owned());
    }
    Ok((expanded, header))
}

fn expand_gzip(bytes: &[u8]) -> Result<(Vec<u8>, GzHeader), String> {
    let decoder = MultiGzDecoder::new(bytes);
    let header = decoder
        .header()
        .cloned()
        .ok_or("Invalid gzip header; copied unchanged")?;
    let mut expanded = Vec::new();
    decoder
        .take(MAX_GZIP_TEXT_BYTES + 1)
        .read_to_end(&mut expanded)
        .map_err(|error| format!("Could not decompress gzip; copied unchanged: {error}"))?;
    if expanded.len() as u64 > MAX_GZIP_TEXT_BYTES {
        return Err("Gzip expands beyond the 64 MiB scan limit; copied unchanged".to_owned());
    }
    Ok((expanded, header))
}

fn write_gzip_text(bytes: &[u8], header: &GzHeader) -> Result<Vec<u8>, String> {
    let mut builder = GzBuilder::new()
        .mtime(header.mtime())
        .operating_system(header.operating_system());
    if let Some(filename) = header.filename() {
        builder = builder.filename(filename);
    }
    if let Some(comment) = header.comment() {
        builder = builder.comment(comment);
    }
    let mut encoder = builder.write(Vec::new(), Compression::fast());
    encoder
        .write_all(bytes)
        .and_then(|()| encoder.finish())
        .map_err(|error| format!("Could not recompress gzip: {error}"))
}

fn count_line(line: &str, find: &str, policy: MatchPolicy) -> usize {
    if find.is_empty() || line.is_empty() {
        return 0;
    }
    let mut search_at = 0usize;
    let mut count = 0usize;
    let mut url_ranges = None;
    while search_at < line.len() {
        let Some((rel_s, rel_e)) =
            brand_rules::find_next_match(&line[search_at..], find, policy.case_sensitive)
        else {
            break;
        };
        let start = search_at + rel_s;
        let end = search_at + rel_e;
        if policy.whole_word && !brand_rules::is_word_boundary_match(line, start, end) {
            search_at = end.max(start + 1);
            continue;
        }
        if policy.links.any()
            && intersects_url(
                url_ranges.get_or_insert_with(|| url_ranges_in(line, policy.links)),
                start,
                end,
            )
        {
            search_at = end.max(start + 1);
            continue;
        }
        count += 1;
        search_at = end.max(start + 1);
    }
    count
}

fn count_ooxml(bytes: &[u8], find: &str, policy: MatchPolicy) -> Result<usize, String> {
    use std::io::Cursor;
    if bytes.len() > 128 * 1024 * 1024 {
        return Err("Office package is larger than 128 MiB; copied unchanged".to_owned());
    }
    let mut archive = open_checked_zip(Cursor::new(bytes))
        .map_err(|_| "Invalid Office ZIP package; copied unchanged".to_owned())?;
    let mut total_uncompressed = 0u64;
    let mut occurrences = 0usize;
    let mut signed_package = false;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|_| "Could not read an Office package entry".to_owned())?;
        if entry.encrypted() || entry.is_symlink() || entry.enclosed_name().is_none() {
            return Err("Office package contains an encrypted, linked, or unsafe entry".to_owned());
        }
        let name = entry
            .name()
            .map_err(|e| e.to_string())?
            .to_ascii_lowercase();
        signed_package |=
            name.starts_with("_xmlsignatures/") || name.ends_with("vbaprojectsignature.bin");
        total_uncompressed = total_uncompressed.saturating_add(entry.size());
        if total_uncompressed > 512 * 1024 * 1024 {
            return Err(
                "Office package expands beyond the 512 MiB safety limit; copied unchanged"
                    .to_owned(),
            );
        }
        if !(name.ends_with(".xml") || name.ends_with(".rels")) {
            continue;
        }
        let mut content = Vec::with_capacity(entry.size().min(8 * 1024 * 1024) as usize);
        read_zip_payload(&mut entry, &mut content)
            .map_err(|e| format!("Could not read Office entry {name}: {e}"))?;
        if let Ok(xml) = String::from_utf8(content) {
            occurrences = occurrences.saturating_add(count_xml(&xml, find, policy));
        }
    }
    if signed_package && occurrences > 0 {
        return Err("Digitally signed Office file; edit would invalidate its signature, so it was left unchanged".to_owned());
    }
    Ok(occurrences)
}

fn count_xml(xml: &str, find: &str, policy: MatchPolicy) -> usize {
    let mut cursor = 0usize;
    let mut count = 0usize;
    while let Some(relative_start) = xml[cursor..].find('<') {
        let start = cursor + relative_start;
        count = count.saturating_add(count_line(&xml[cursor..start], find, policy));
        let Some(tag_length) = xml_tag_end(&xml[start..]) else {
            return count;
        };
        let end = start + tag_length;
        if policy.links != LinkProtection::ALL {
            count =
                count.saturating_add(replace_link_attributes(&xml[start..end], find, "", policy).1);
        }
        cursor = end;
    }
    count.saturating_add(count_line(&xml[cursor..], find, policy))
}

fn replace_content_bytes(
    bytes: &[u8],
    find: &str,
    replace: &str,
    policy: MatchPolicy,
) -> Result<(Vec<u8>, usize), String> {
    let (text, encoding) = decode_text(bytes)?;
    if matches!(encoding, TextEncoding::SingleByte) && (!find.is_ascii() || !replace.is_ascii()) {
        return Err(
            "Unidentified single-byte encoding supports ASCII find and replace only".to_owned(),
        );
    }
    let mut output = String::with_capacity(text.len());
    let mut occurrences = 0usize;
    for chunk in text.split_inclusive('\n') {
        let (line, ending) = if let Some(without_lf) = chunk.strip_suffix('\n') {
            if let Some(without_cr) = without_lf.strip_suffix('\r') {
                (without_cr, "\r\n")
            } else {
                (without_lf, "\n")
            }
        } else {
            (chunk, "")
        };
        let (replaced, count) = replace_line(line, find, replace, policy);
        output.push_str(&replaced);
        output.push_str(ending);
        occurrences = occurrences.saturating_add(count);
    }
    Ok((encode_text(&output, encoding)?, occurrences))
}

fn encode_text(text: &str, encoding: TextEncoding) -> Result<Vec<u8>, String> {
    let mut encoded = Vec::with_capacity(text.len());
    match encoding {
        TextEncoding::Utf8 => encoded.extend_from_slice(text.as_bytes()),
        TextEncoding::Utf8Bom => {
            encoded.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            encoded.extend_from_slice(text.as_bytes());
        }
        TextEncoding::Utf16Le
        | TextEncoding::Utf16Be
        | TextEncoding::Utf16LeNoBom
        | TextEncoding::Utf16BeNoBom => {
            let little = matches!(encoding, TextEncoding::Utf16Le | TextEncoding::Utf16LeNoBom);
            let has_bom = matches!(encoding, TextEncoding::Utf16Le | TextEncoding::Utf16Be);
            if has_bom {
                encoded.extend_from_slice(if little { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
            }
            for unit in text.encode_utf16() {
                let bytes = if little {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                };
                encoded.extend_from_slice(&bytes);
            }
        }
        TextEncoding::SingleByte => {
            for ch in text.chars() {
                if u32::from(ch) > u32::from(u8::MAX) {
                    return Err(
                        "Replacement cannot be represented in this single-byte text file"
                            .to_owned(),
                    );
                }
                encoded.push(ch as u8);
            }
        }
    }
    Ok(encoded)
}

fn replace_line(line: &str, find: &str, replace: &str, policy: MatchPolicy) -> (String, usize) {
    let (output, count, _, _) = replace_line_detailed(line, find, replace, policy);
    (output, count)
}

fn replace_line_detailed(
    line: &str,
    find: &str,
    replace: &str,
    policy: MatchPolicy,
) -> (String, usize, Vec<String>, Vec<String>) {
    if find.is_empty() || line.is_empty() {
        return (line.to_owned(), 0, Vec::new(), Vec::new());
    }
    let mut output = String::with_capacity(line.len());
    let (mut cursor, mut search_at, mut occurrences) = (0usize, 0usize, 0usize);
    let mut url_ranges = None;
    let mut matched_terms = Vec::new();
    let mut replacement_terms = Vec::new();
    while search_at < line.len() {
        let Some((rel_s, rel_e)) =
            brand_rules::find_next_match(&line[search_at..], find, policy.case_sensitive)
        else {
            break;
        };
        let start = search_at + rel_s;
        let end = search_at + rel_e;
        if policy.whole_word && !brand_rules::is_word_boundary_match(line, start, end) {
            search_at = end.max(start + 1);
            continue;
        }
        if policy.links.any()
            && intersects_url(
                url_ranges.get_or_insert_with(|| url_ranges_in(line, policy.links)),
                start,
                end,
            )
        {
            search_at = end.max(start + 1);
            continue;
        }
        let matched = &line[start..end];
        let actual_replace = if policy.preserve_case && !policy.case_sensitive {
            brand_rules::apply_case_template(matched, replace)
        } else {
            replace.to_owned()
        };
        output.push_str(&line[cursor..start]);
        output.push_str(&actual_replace);
        if matched_terms.len() < 8 {
            if !matched_terms.iter().any(|t| t == matched) {
                matched_terms.push(matched.to_owned());
            }
            if !actual_replace.is_empty() && !replacement_terms.iter().any(|t| t == &actual_replace)
            {
                replacement_terms.push(actual_replace);
            }
        }
        cursor = end;
        search_at = end.max(start + 1);
        occurrences += 1;
    }
    if occurrences == 0 {
        (line.to_owned(), 0, Vec::new(), Vec::new())
    } else {
        output.push_str(&line[cursor..]);
        (output, occurrences, matched_terms, replacement_terms)
    }
}

fn url_ranges_in(line: &str, policy: LinkProtection) -> Vec<Range<usize>> {
    let lowercase = line.to_ascii_lowercase();
    let mut starts: Vec<usize> = URL_PREFIXES
        .iter()
        .filter(|prefix| policy.protects(prefix))
        .flat_map(|prefix| lowercase.match_indices(*prefix).map(|(start, _)| start))
        .collect();
    starts.sort_unstable();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for start in starts {
        if ranges.last().is_some_and(|range| range.end > start) {
            continue;
        }
        let end = line[start..]
            .find(|ch: char| {
                ch.is_whitespace() || matches!(ch, '"' | '\'' | '`' | '<' | '>' | ')' | '}' | '\\')
            })
            .map_or(line.len(), |offset| start + offset);
        ranges.push(start..end);
    }
    ranges
}

fn intersects_url(ranges: &[Range<usize>], start: usize, end: usize) -> bool {
    ranges
        .get(ranges.partition_point(|range| range.end <= start))
        .is_some_and(|range| range.start < end)
}

fn normalize_extensions(values: &[String]) -> Vec<String> {
    clean_patterns(values)
        .into_iter()
        .map(|value| {
            let value = value.to_ascii_lowercase();
            if value == "(no extension)"
                || value.starts_with('.')
                || value.contains('*')
                || value.contains('?')
            {
                value
            } else {
                format!(".{value}")
            }
        })
        .collect()
}

pub fn extension_allowed(extension: &str, include: &[String], exclude: &[String]) -> bool {
    let normalized = extension.to_ascii_lowercase();
    if exclude
        .iter()
        .any(|item| extension_matches(&normalized, item))
    {
        return false;
    }
    include.is_empty()
        || include
            .iter()
            .any(|item| extension_matches(&normalized, item))
}

fn extension_matches(extension: &str, pattern: &str) -> bool {
    if pattern.contains('*') || pattern.contains('?') {
        wildcard_match(pattern.as_bytes(), extension.as_bytes())
    } else {
        extension.eq_ignore_ascii_case(pattern)
    }
}

fn wildcard_match(pattern: &[u8], value: &[u8]) -> bool {
    let (mut p, mut v, mut star, mut retry) = (0usize, 0usize, None, 0usize);
    while v < value.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p].eq_ignore_ascii_case(&value[v])) {
            p += 1;
            v += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            p += 1;
            retry = v;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            retry += 1;
            v = retry;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

pub fn name_change(name: &OsStr, options: &ScanOptions) -> (OsString, usize) {
    if options.skip_names {
        return (name.to_os_string(), 0);
    }
    if options.protect_license_files && is_license_file(Path::new(name)) {
        return (name.to_os_string(), 0);
    }
    let Some(name_text) = name.to_str() else {
        return (name.to_os_string(), 0);
    };
    let mut output = name_text.to_owned();
    let mut count = 0;
    let policy = MatchPolicy {
        case_sensitive: options.case_sensitive,
        preserve_case: options.preserve_case,
        whole_word: options.whole_word,
        links: LinkProtection::NONE,
    };
    for (find, replace) in options.rules() {
        let (next, found) = replace_line(&output, find, replace, policy);
        output = next;
        count += found;
    }
    if output == name_text {
        return (name.to_os_string(), 0);
    }
    (output.into(), count)
}

fn folder_matches(patterns: &[String], globs: &GlobSet, path: &Path) -> bool {
    let mut prefix = String::new();
    for component in path.components() {
        let name = component.as_os_str().to_string_lossy();
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(&name);
        if patterns
            .iter()
            .any(|pattern| pattern.eq_ignore_ascii_case(&name))
            || globs.is_match(&prefix)
            || globs.is_match(format!("{prefix}/"))
        {
            return true;
        }
    }
    false
}

fn make_glob_set(patterns: &[String]) -> Result<GlobSet, String> {
    let mut builder = GlobSetBuilder::new();
    for pattern in clean_patterns(patterns) {
        let pattern = pattern.replace('\\', "/");
        let glob = GlobBuilder::new(&pattern)
            .case_insensitive(true)
            .build()
            .map_err(|error| format!("Invalid folder pattern '{pattern}': {error}"))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|error| format!("Could not prepare folder filters: {error}"))
}

fn clean_patterns(values: &[String]) -> Vec<String> {
    values
        .iter()
        .flat_map(|value| value.lines())
        .flat_map(|line| line.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_matches('/').replace('\\', "/"))
        .collect()
}

pub fn extension_name(path: &Path) -> String {
    path.file_name()
        .and_then(OsStr::to_str)
        .and_then(|name| {
            if name.starts_with('.') && name.matches('.').count() == 1 {
                None
            } else {
                name.rsplit_once('.').map(|(_, ext)| ext)
            }
        })
        .map(|ext| format!(".{}", ext.to_ascii_lowercase()))
        .unwrap_or_else(|| "(no extension)".to_owned())
}

pub fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub fn content_fingerprint(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn accumulate_skips(target: &mut Vec<SkippedRecord>, total: &mut usize, skips: Vec<SkippedRecord>) {
    *total = total.saturating_add(skips.len());
    target.extend(skips);
}

fn push_skip(
    target: &mut Vec<SkippedRecord>,
    path: String,
    reason: String,
    category: SkipCategory,
    contains_find_term: bool,
    is_branding_asset: bool,
) {
    target.push(SkippedRecord {
        path,
        reason,
        category,
        contains_find_term,
        is_branding_asset,
    });
}

pub fn is_license_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let upper = name.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or(&upper);
    matches!(
        stem,
        "LICENSE" | "LICENCE" | "NOTICE" | "COPYING" | "PATENTS" | "UNLICENSE"
    )
}

pub fn is_branding_asset_path(path: &Path, options: &ScanOptions) -> bool {
    let ext = extension_name(path);
    let is_visual = matches!(
        ext.as_str(),
        ".png" | ".jpg" | ".jpeg" | ".webp" | ".ico" | ".icns" | ".bmp" | ".gif" | ".tiff" | ".psd"
    );
    let lower_name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let asset_keyword = [
        "logo", "icon", "favicon", "banner", "splash", "brand", "wordmark",
    ]
    .iter()
    .any(|kw| lower_name.contains(kw));
    let matches_find = options
        .rules()
        .any(|(find, _)| brand_rules::find_next_match(&lower_name, find, false).is_some());
    is_visual && (asset_keyword || matches_find) || matches!(ext.as_str(), ".ico" | ".icns")
}

pub fn classify_skip_category(path: &Path, reason: &str) -> SkipCategory {
    let lower_reason = reason.to_ascii_lowercase();
    if lower_reason.contains("license") {
        return SkipCategory::LicenseProtected;
    }
    if lower_reason.contains("digitally signed") {
        return SkipCategory::SignedOffice;
    }
    if lower_reason.contains("larger than")
        || lower_reason.contains("grew beyond")
        || lower_reason.contains("64 mib")
        || lower_reason.contains("128 mib")
        || lower_reason.contains("512 mib")
    {
        return SkipCategory::TooLarge;
    }
    if lower_reason.contains("symbolic link") || lower_reason.contains("reparse") {
        return SkipCategory::Symlink;
    }
    if lower_reason.contains("could not") {
        return SkipCategory::PermissionOrIo;
    }
    match extension_name(path).as_str() {
        ".exe" | ".dll" | ".sys" | ".lib" | ".so" | ".dylib" | ".pdb" | ".obj" | ".o"
        | ".class" | ".wasm" | ".node" | ".bin" | ".msi" => SkipCategory::BinaryExecutable,
        ".png" | ".jpg" | ".jpeg" | ".webp" | ".ico" | ".icns" | ".bmp" | ".gif" | ".tiff"
        | ".psd" | ".mp3" | ".mp4" | ".wav" | ".ogg" | ".avi" | ".mov" | ".mkv" | ".woff"
        | ".woff2" | ".ttf" | ".otf" | ".eot" => SkipCategory::ImageOrAsset,
        ".pdf" | ".doc" | ".xls" | ".ppt" | ".rtf" => SkipCategory::Document,
        ".zip" | ".tar" | ".gz" | ".tgz" | ".7z" | ".rar" | ".xz" | ".bz2" | ".zst" => {
            SkipCategory::Archive
        }
        _ if lower_reason.contains("binary") || lower_reason.contains("encoding") => {
            SkipCategory::Encoding
        }
        _ => SkipCategory::Other,
    }
}

pub fn binary_contains_any_term(bytes: &[u8], options: &ScanOptions) -> bool {
    if bytes.is_empty() {
        return false;
    }
    for (find, _) in options.rules() {
        if find.len() < 2 {
            continue;
        }
        let needle = find.as_bytes();
        if needle.len() <= bytes.len()
            && bytes.windows(needle.len()).any(|w| {
                if options.case_sensitive {
                    w == needle
                } else if needle.is_ascii() {
                    w.eq_ignore_ascii_case(needle)
                } else {
                    w == needle
                }
            })
        {
            return true;
        }
        // Check UTF-16LE and UTF-16BE representations (common in Windows EXE/DLL resources).
        let utf16_units: Vec<u16> = find.encode_utf16().collect();
        let le_bytes: Vec<u8> = utf16_units.iter().flat_map(|u| u.to_le_bytes()).collect();
        if le_bytes.len() <= bytes.len() && bytes.windows(le_bytes.len()).any(|w| w == le_bytes) {
            return true;
        }
        let be_bytes: Vec<u8> = utf16_units.iter().flat_map(|u| u.to_be_bytes()).collect();
        if be_bytes.len() <= bytes.len() && bytes.windows(be_bytes.len()).any(|w| w == be_bytes) {
            return true;
        }
    }
    false
}

fn report_progress(
    sender: &Sender<ScanEvent>,
    visited: usize,
    text_scanned: usize,
    matches: usize,
    bytes_read: u64,
) {
    let _ = sender.send(ScanEvent::Progress(ScanProgress {
        visited,
        text_scanned,
        matches,
        bytes_read,
    }));
}

fn is_ooxml(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(OsStr::to_str)
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "docx"
            | "docm"
            | "dotx"
            | "dotm"
            | "xlsx"
            | "xlsm"
            | "xltx"
            | "xltm"
            | "pptx"
            | "pptm"
            | "potx"
            | "potm"
            | "ppsx"
            | "ppsm"
    )
}

fn replace_ooxml(
    bytes: &[u8],
    find: &str,
    replace: &str,
    policy: MatchPolicy,
) -> Result<(Vec<u8>, usize), String> {
    use std::io::{Cursor, Write};
    use zip::{ZipWriter, write::SimpleFileOptions};
    if bytes.len() > 128 * 1024 * 1024 {
        return Err("Office package is larger than 128 MiB; copied unchanged".to_owned());
    }
    if replace
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(
            "Replacement contains characters Office documents cannot store; copied unchanged"
                .to_owned(),
        );
    }
    let mut archive = open_checked_zip(Cursor::new(bytes))
        .map_err(|_| "Invalid Office ZIP package; copied unchanged".to_owned())?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::with_capacity(bytes.len())));
    let mut total_uncompressed = 0u64;
    let mut occurrence_count = 0usize;
    let mut signed_package = false;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|_| "Could not read an Office package entry".to_owned())?;
        if entry.encrypted() || entry.is_symlink() || entry.enclosed_name().is_none() {
            return Err("Office package contains an encrypted, linked, or unsafe entry".to_owned());
        }
        total_uncompressed = total_uncompressed.saturating_add(entry.size());
        if total_uncompressed > 512 * 1024 * 1024 {
            return Err(
                "Office package expands beyond the 512 MiB safety limit; copied unchanged"
                    .to_owned(),
            );
        }
        let name = entry.name().map_err(|e| e.to_string())?.into_owned();
        let lower_name = name.to_ascii_lowercase();
        signed_package |= lower_name.starts_with("_xmlsignatures/")
            || lower_name.ends_with("vbaprojectsignature.bin");
        let mut content = Vec::with_capacity(entry.size().min(32 * 1024 * 1024) as usize);
        read_zip_payload(&mut entry, &mut content)
            .map_err(|e| format!("Could not read Office entry {name}: {e}"))?;
        let options = SimpleFileOptions::default()
            .compression_method(entry.compression())
            .last_modified_time(entry.last_modified().unwrap_or_default())
            .unix_permissions(entry.unix_mode().unwrap_or(if entry.is_dir() {
                0o755
            } else {
                0o644
            }));
        if entry.is_dir() {
            writer
                .add_directory(name, options)
                .map_err(|error| format!("Could not rebuild Office folder: {error}"))?;
        } else {
            if (lower_name.ends_with(".xml") || lower_name.ends_with(".rels"))
                && let Ok(xml) = std::str::from_utf8(&content)
            {
                let (changed, count) = replace_xml(xml, find, replace, policy);
                if count > 0 {
                    content = changed.into_bytes();
                    occurrence_count = occurrence_count.saturating_add(count);
                }
            }
            writer
                .start_file(name, options)
                .map_err(|error| format!("Could not rebuild Office file: {error}"))?;
            writer
                .write_all(&content)
                .map_err(|error| format!("Could not write Office entry: {error}"))?;
        }
    }
    if signed_package && occurrence_count > 0 {
        return Err("Digitally signed Office file; edit would invalidate its signature, so it was left unchanged".to_owned());
    }
    let cursor = writer
        .finish()
        .map_err(|error| format!("Could not finish Office package: {error}"))?;
    Ok((cursor.into_inner(), occurrence_count))
}

fn replace_xml(xml: &str, find: &str, replace: &str, policy: MatchPolicy) -> (String, usize) {
    let mut output = String::with_capacity(xml.len());
    let mut cursor = 0usize;
    let mut count = 0usize;
    while let Some(relative_start) = xml[cursor..].find('<') {
        let start = cursor + relative_start;
        let (text, found) = replace_xml_text(&xml[cursor..start], find, replace, policy);
        output.push_str(&text);
        count += found;
        let Some(tag_length) = xml_tag_end(&xml[start..]) else {
            output.push_str(&xml[start..]);
            return (output, count);
        };
        let end = start + tag_length;
        let tag = &xml[start..end];
        let (tag, found) = if policy.links != LinkProtection::ALL {
            replace_link_attributes(tag, find, replace, policy)
        } else {
            (tag.to_owned(), 0)
        };
        output.push_str(&tag);
        count += found;
        cursor = end;
    }
    if cursor < xml.len() {
        let (text, found) = replace_xml_text(&xml[cursor..], find, replace, policy);
        output.push_str(&text);
        count += found;
    }
    (output, count)
}

fn replace_xml_text(text: &str, find: &str, replace: &str, policy: MatchPolicy) -> (String, usize) {
    let escaped = xml_escape_text(replace);
    replace_line(text, find, &escaped, policy)
}

fn xml_tag_end(rest: &str) -> Option<usize> {
    for (start, end) in [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>")] {
        if let Some(body) = rest.strip_prefix(start) {
            return body
                .find(end)
                .map(|offset| start.len() + offset + end.len());
        }
    }
    let mut quote = None;
    for (offset, byte) in rest.bytes().enumerate().skip(1) {
        match quote {
            Some(active) if byte == active => quote = None,
            None if matches!(byte, b'\'' | b'"') => quote = Some(byte),
            None if byte == b'>' => return Some(offset + 1),
            _ => {}
        }
    }
    None
}

fn replace_link_attributes(
    tag: &str,
    find: &str,
    replace: &str,
    policy: MatchPolicy,
) -> (String, usize) {
    let attributes = xml_attribute_values(tag);
    let external_relationship = attributes.iter().any(|(name, range, _)| {
        name.eq_ignore_ascii_case("TargetMode")
            && tag[range.clone()].eq_ignore_ascii_case("External")
    });
    let mut output = String::with_capacity(tag.len());
    let mut cursor = 0;
    let mut total = 0;
    let attr_policy = MatchPolicy {
        links: LinkProtection::NONE,
        ..policy
    };
    for (name, range, quote) in attributes {
        let value = &tag[range.clone()];
        let lower_name = name.to_ascii_lowercase();
        let is_link = match lower_name.as_str() {
            "target" => external_relationship,
            "href" | "src" | "action" | "location" | "url" => true,
            _ => false,
        };
        let lower_value = value.to_ascii_lowercase();
        let scheme = URL_PREFIXES
            .iter()
            .find(|prefix| lower_value.starts_with(**prefix));
        if !is_link || policy.links.protects(scheme.copied().unwrap_or("")) {
            continue;
        }
        let (changed, count) = replace_line(
            value,
            find,
            &xml_escape_attribute(replace, quote),
            attr_policy,
        );
        if count > 0 {
            output.push_str(&tag[cursor..range.start]);
            output.push_str(&changed);
            total += count;
            cursor = range.end;
        }
    }
    if cursor == 0 {
        (tag.to_owned(), 0)
    } else {
        output.push_str(&tag[cursor..]);
        (output, total)
    }
}

fn xml_attribute_values(tag: &str) -> Vec<(&str, Range<usize>, u8)> {
    let mut attributes = Vec::new();
    if tag.starts_with("<!") || tag.starts_with("<?") || tag.starts_with("</") {
        return attributes;
    }
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\'' && bytes[i] != b'"' {
            i += 1;
            continue;
        }
        let quote = bytes[i];
        let value_start = i + 1;
        let Some(close_rel) = bytes[value_start..].iter().position(|byte| *byte == quote) else {
            break;
        };
        let value_end = value_start + close_rel;
        if let Some(before_equals) = tag[..i].trim_end().strip_suffix('=') {
            let name = before_equals
                .trim_end()
                .rsplit(char::is_whitespace)
                .next()
                .unwrap_or("");
            attributes.push((name, value_start..value_end, quote));
        }
        i = value_end + 1;
    }
    attributes
}

fn xml_escape_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn xml_escape_attribute(value: &str, quote: u8) -> String {
    let mut value = xml_escape_text(value);
    if quote == b'"' {
        value = value.replace('"', "&quot;");
    } else {
        value = value.replace('\'', "&apos;");
    }
    value
}

pub fn parse_filter_text(value: &str) -> Vec<String> {
    clean_patterns(&[value.to_owned()])
}
