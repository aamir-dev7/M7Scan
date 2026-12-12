use crate::scanner::{self, ScanOptions, ScanSummary};
use crossbeam_channel::unbounded;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub struct Verification {
    pub hits: usize,
    pub name_hits: usize,
    pub skipped: usize,
    pub report: Value,
}

pub fn verify(
    path: PathBuf,
    applied: ScanOptions,
    cancel: Arc<AtomicBool>,
) -> Result<Verification, String> {
    let mut verification = Verification {
        hits: 0,
        name_hits: 0,
        skipped: 0,
        report: Value::Null,
    };
    let mut results = Vec::new();
    let mut seen = BTreeSet::new();
    for (find, _) in applied.rules() {
        let key = if applied.case_sensitive {
            find.to_owned()
        } else {
            find.to_ascii_lowercase()
        };
        if !seen.insert(key) {
            continue;
        }
        let options = ScanOptions {
            find: find.to_owned(),
            case_sensitive: applied.case_sensitive,
            include_urls: true,
            max_file_size_mib: applied.max_file_size_mib,
            ..Default::default()
        };
        let (tx, _rx) = unbounded();
        let scan = scanner::scan_inputs(vec![path.clone()], options, Arc::clone(&cancel), tx)?;
        if scan.cancelled || cancel.load(Ordering::Relaxed) {
            return Err("Export verification cancelled".to_owned());
        }
        verification.hits += scan.match_count;
        verification.name_hits += scan.path_match_count;
        verification.skipped = verification.skipped.max(scan.skipped_count);
        results.push(json!({"find": find, "results": summarize(&scan)}));
    }
    verification.report = json!({"folder": path, "content_matches": verification.hits, "path_matches": verification.name_hits, "skipped_entries": verification.skipped, "rules": results});
    Ok(verification)
}

fn summarize(scan: &ScanSummary) -> Value {
    json!({
        "files_checked": scan.files_visited,
        "files_searched": scan.text_scanned,
        "content_matches": scan.match_count,
        "path_matches": scan.path_match_count,
        "matched_files": scan.matched_files.iter().map(|file| json!({"path": file.full_path, "matches": file.match_count})).collect::<Vec<_>>(),
        "matched_paths": scan.matched_paths,
        "skipped": scan.skipped_examples.iter().map(|skip| json!({"path": skip.path, "reason": skip.reason})).collect::<Vec<_>>()
    })
}

pub fn save_report(
    path: &Path,
    preview: &ScanSummary,
    options: &ScanOptions,
    verification: Option<&Verification>,
) -> Result<(), String> {
    let report = json!({
        "inputs": preview.inputs,
        "preview": summarize(preview),
        "unticked": options.excluded_paths,
        "include_folders": options.include_folders,
        "exclude_folders": options.exclude_folders,
        "include_extensions": options.include_extensions,
        "exclude_extensions": options.exclude_extensions,
        "skip_git": options.skip_git,
        "respect_ignore_files": options.respect_ignore,
        "export_verification": verification.map(|result| &result.report),
    });
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                "A file already exists at the report destination. Choose a new filename.".to_owned()
            } else {
                error.to_string()
            }
        })?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer_pretty(&mut writer, &report).map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())
}
