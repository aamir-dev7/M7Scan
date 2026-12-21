use crate::{
    git_rebrand::{self, GitLeftover, GitRebrandOutcome, GitRuleSet},
    scanner::{self, ScanOptions, ScanSummary},
};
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

#[derive(Clone, Debug)]
pub struct LeftoverEntry {
    pub kind: String,
    pub path: String,
    pub reason: String,
    pub matches: usize,
}

pub struct Verification {
    pub hits: usize,
    pub name_hits: usize,
    pub skipped: usize,
    pub binary_alerts: usize,
    pub git_leftovers: Vec<GitLeftover>,
    pub leftovers: Vec<LeftoverEntry>,
    pub report: Value,
}

impl Verification {
    pub fn total_leftovers(&self) -> usize {
        self.hits + self.name_hits + self.binary_alerts + self.git_leftovers.len()
    }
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
        binary_alerts: 0,
        git_leftovers: Vec::new(),
        leftovers: Vec::new(),
        report: Value::Null,
    };
    let mut results = Vec::new();
    let mut seen = BTreeSet::new();
    for (find, _) in applied.rules() {
        let key = if applied.case_sensitive {
            find.to_owned()
        } else {
            find.to_lowercase()
        };
        if !seen.insert(key) {
            continue;
        }
        let options = ScanOptions {
            find: find.to_owned(),
            case_sensitive: applied.case_sensitive,
            preserve_case: false,
            whole_word: applied.whole_word,
            include_urls: true,
            skip_git: true,
            detect_binary_leftovers: true,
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

        for matched in &scan.matched_files {
            let reason = classify_leftover_reason(&matched.full_path, &applied);
            verification.leftovers.push(LeftoverEntry {
                kind: "content".to_owned(),
                path: matched.full_path.display().to_string(),
                reason,
                matches: matched.match_count,
            });
        }
        for matched_path in &scan.matched_paths {
            let reason = classify_leftover_reason(matched_path, &applied);
            verification.leftovers.push(LeftoverEntry {
                kind: "path_name".to_owned(),
                path: matched_path.display().to_string(),
                reason,
                matches: 1,
            });
        }
        for skip in &scan.skipped_examples {
            if skip.contains_find_term {
                verification.binary_alerts += 1;
                verification.leftovers.push(LeftoverEntry {
                    kind: "binary_alert".to_owned(),
                    path: skip.path.clone(),
                    reason: format!(
                        "{} (contains matching text bytes; review manually)",
                        skip.category.label()
                    ),
                    matches: 1,
                });
            }
        }
        results.push(json!({"find": find, "results": summarize(&scan)}));
    }

    let git_rules = GitRuleSet {
        pairs: applied
            .rules()
            .map(|(f, r)| (f.to_owned(), r.to_owned()))
            .collect(),
        case_sensitive: applied.case_sensitive,
        preserve_case: false,
        whole_word: applied.whole_word,
    };
    let git_leftovers = git_rebrand::audit_git_leftovers(&path, &git_rules);
    for item in &git_leftovers {
        verification.leftovers.push(LeftoverEntry {
            kind: format!("git_{}", item.kind),
            path: item.value.clone(),
            reason: format!(
                "Remaining Git {} match for '{}'",
                item.kind, item.matched_term
            ),
            matches: 1,
        });
    }
    verification.git_leftovers = git_leftovers;

    verification.report = json!({
        "folder": path,
        "content_matches": verification.hits,
        "path_matches": verification.name_hits,
        "binary_alerts": verification.binary_alerts,
        "git_leftovers": verification.git_leftovers,
        "skipped_entries": verification.skipped,
        "rules": results,
    });
    Ok(verification)
}

fn classify_leftover_reason(path: &Path, applied: &ScanOptions) -> String {
    if applied.excluded_paths.iter().any(|ex| path.starts_with(ex)) {
        return "Unticked / excluded in source tree".to_owned();
    }
    if applied.protect_license_files && scanner::is_license_file(path) {
        return "Protected license/attribution file".to_owned();
    }
    if applied.protected_links.https
        || applied.protected_links.http
        || applied.protected_links.other
    {
        return "Protected URL or rule interaction (inspect file)".to_owned();
    }
    if !applied.additional_rules.is_empty() {
        return "Matched by rule order or reintroduced by later replacement".to_owned();
    }
    "Remaining literal match (review file)".to_owned()
}

fn summarize(scan: &ScanSummary) -> Value {
    json!({
        "files_checked": scan.files_visited,
        "files_searched": scan.text_scanned,
        "content_matches": scan.match_count,
        "path_matches": scan.path_match_count,
        "matched_files": scan.matched_files.iter().map(|file| json!({"path": file.full_path, "matches": file.match_count})).collect::<Vec<_>>(),
        "matched_paths": scan.matched_paths,
        "skipped": scan.skipped_examples.iter().map(|skip| json!({
            "path": skip.path,
            "reason": skip.reason,
            "category": skip.category.label(),
            "contains_find_term": skip.contains_find_term,
            "is_branding_asset": skip.is_branding_asset
        })).collect::<Vec<_>>()
    })
}

#[cfg(test)]
pub fn save_report(
    path: &Path,
    preview: &ScanSummary,
    options: &ScanOptions,
    verification: Option<&Verification>,
) -> Result<(), String> {
    save_report_with_git(path, preview, options, verification, None)
}

pub fn save_report_with_git(
    path: &Path,
    preview: &ScanSummary,
    options: &ScanOptions,
    verification: Option<&Verification>,
    git_outcome: Option<&GitRebrandOutcome>,
) -> Result<(), String> {
    let report = json!({
        "inputs": preview.inputs,
        "preview": summarize(preview),
        "unticked": options.excluded_paths,
        "include_folders": options.include_folders,
        "exclude_folders": options.exclude_folders,
        "include_extensions": options.include_extensions,
        "exclude_extensions": options.exclude_extensions,
        "preserve_case": options.preserve_case,
        "whole_word": options.whole_word,
        "protect_license_files": options.protect_license_files,
        "skip_git": options.skip_git,
        "respect_ignore_files": options.respect_ignore,
        "git_rebrand": git_outcome.map(|outcome| json!({
            "mode": outcome.mode.label(),
            "summary": outcome.summary,
            "warnings": outcome.warnings,
        })),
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
