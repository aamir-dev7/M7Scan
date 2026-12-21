use crate::brand_rules;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GitMode {
    #[default]
    LeaveUntouched,
    FreshInit,
    RewriteHistory,
}

impl GitMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::LeaveUntouched => "Leave Git untouched",
            Self::FreshInit => "Fresh Git repo (Recommended)",
            Self::RewriteHistory => "Rewrite Git history (Advanced)",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct GitConfig {
    pub mode: GitMode,
    pub branch: String,
    pub author_name: String,
    pub author_email: String,
    pub commit_message: String,
    pub remote_origin: String,
    pub replace_remote_urls: bool,
    pub rewrite_messages: bool,
    pub rewrite_refs: bool,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            mode: GitMode::LeaveUntouched,
            branch: "main".to_owned(),
            author_name: String::new(),
            author_email: String::new(),
            commit_message: "Initial commit".to_owned(),
            remote_origin: String::new(),
            replace_remote_urls: true,
            rewrite_messages: true,
            rewrite_refs: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct GitInfo {
    pub git_available: bool,
    pub git_version: String,
    pub has_repo: bool,
    pub branch: String,
    pub commit_count: usize,
    pub remotes: Vec<(String, String)>,
    pub authors: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct GitRebrandOutcome {
    pub mode: GitMode,
    pub summary: String,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GitLeftover {
    pub kind: String,
    pub value: String,
    pub matched_term: String,
}

#[derive(Clone, Debug)]
pub struct GitRuleSet {
    pub pairs: Vec<(String, String)>,
    pub case_sensitive: bool,
    pub preserve_case: bool,
    pub whole_word: bool,
}

impl GitRuleSet {
    fn apply(&self, input: &str) -> (String, usize) {
        let mut current = input.to_owned();
        let mut total = 0usize;
        for (find, replace) in &self.pairs {
            if find.is_empty() {
                continue;
            }
            let (next, hits) = apply_text_rule(
                &current,
                find,
                replace,
                self.case_sensitive,
                self.preserve_case,
                self.whole_word,
            );
            current = next;
            total += hits;
        }
        (current, total)
    }

    fn first_match(&self, input: &str) -> Option<String> {
        for (find, _) in &self.pairs {
            if find.is_empty() {
                continue;
            }
            let mut search_from = 0usize;
            while search_from < input.len() {
                let Some((rel_s, rel_e)) =
                    brand_rules::find_next_match(&input[search_from..], find, self.case_sensitive)
                else {
                    break;
                };
                let start = search_from + rel_s;
                let end = search_from + rel_e;
                if self.whole_word && !brand_rules::is_word_boundary_match(input, start, end) {
                    search_from = end.max(start + 1);
                    continue;
                }
                return Some(find.clone());
            }
        }
        None
    }
}

pub fn git_command() -> Command {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn detect_git(root: &Path) -> GitInfo {
    let mut info = GitInfo::default();
    if let Ok(output) = git_command().arg("--version").output()
        && output.status.success()
    {
        info.git_available = true;
        info.git_version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    }
    if !root.join(".git").exists() {
        return info;
    }
    info.has_repo = true;
    if !info.git_available {
        return info;
    }
    if let Ok(out) = git_command()
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        && out.status.success()
    {
        info.branch = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    }
    if let Ok(out) = git_command()
        .arg("-C")
        .arg(root)
        .args(["rev-list", "--all", "--count"])
        .output()
        && out.status.success()
    {
        info.commit_count = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .unwrap_or(0);
    }
    if let Ok(out) = git_command()
        .arg("-C")
        .arg(root)
        .args(["remote", "-v"])
        .output()
        && out.status.success()
    {
        let mut seen = BTreeSet::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            if let (Some(name), Some(url)) = (parts.next(), parts.next())
                && seen.insert((name.to_owned(), url.to_owned()))
            {
                info.remotes.push((name.to_owned(), url.to_owned()));
            }
        }
    }
    if let Ok(out) = git_command()
        .arg("-C")
        .arg(root)
        .args(["log", "--all", "-n", "500", "--format=%an <%ae>"])
        .output()
        && out.status.success()
    {
        let mut authors = BTreeSet::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                authors.insert(trimmed.to_owned());
            }
        }
        info.authors = authors.into_iter().take(12).collect();
    }
    info
}

pub fn apply_git_rebrand(
    target_dir: &Path,
    cfg: &GitConfig,
    rules: &GitRuleSet,
    cancel: &AtomicBool,
) -> Result<Option<GitRebrandOutcome>, String> {
    if cfg.mode == GitMode::LeaveUntouched {
        return Ok(None);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Git rebranding cancelled.".to_owned());
    }
    ensure_git_available()?;
    match cfg.mode {
        GitMode::LeaveUntouched => Ok(None),
        GitMode::FreshInit => apply_fresh_init(target_dir, cfg, cancel).map(Some),
        GitMode::RewriteHistory => apply_rewrite_history(target_dir, cfg, rules, cancel).map(Some),
    }
}

fn ensure_git_available() -> Result<(), String> {
    let ok = git_command()
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !ok {
        return Err(
            "Git CLI (git.exe) was not found in PATH. Install Git for Windows or choose 'Leave Git untouched'."
                .to_owned(),
        );
    }
    Ok(())
}

fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = git_command()
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|error| format!("Could not run git {}: {error}", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("git {} failed: {detail}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn apply_fresh_init(
    target_dir: &Path,
    cfg: &GitConfig,
    cancel: &AtomicBool,
) -> Result<GitRebrandOutcome, String> {
    let branch = cfg.branch.trim();
    let branch = if branch.is_empty() { "main" } else { branch };
    if !git_command()
        .args(["check-ref-format", "--branch", branch])
        .output()
        .is_ok_and(|out| out.status.success())
    {
        return Err(format!("'{branch}' is not a valid Git branch name."));
    }
    let git_dir = target_dir.join(".git");
    if git_dir.exists() {
        clear_readonly_and_remove(&git_dir)?;
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Git rebranding cancelled.".to_owned());
    }
    run_git(target_dir, &["init", "-b", branch])?;
    let name = cfg.author_name.trim();
    let email = cfg.author_email.trim();
    if !name.is_empty() {
        run_git(target_dir, &["config", "user.name", name])?;
    }
    if !email.is_empty() {
        run_git(target_dir, &["config", "user.email", email])?;
    }
    let remote = cfg.remote_origin.trim();
    if !remote.is_empty() {
        run_git(target_dir, &["remote", "add", "origin", remote])?;
    }
    run_git(target_dir, &["add", "-A"])?;
    let message = cfg.commit_message.trim();
    let message = if message.is_empty() {
        "Initial commit"
    } else {
        message
    };
    let mut warnings = Vec::new();
    match run_git(target_dir, &["commit", "-m", message]) {
        Ok(_) => {}
        Err(error) => {
            if error.contains("nothing to commit") {
                warnings.push("No files were available to commit.".to_owned());
            } else if error.contains("Author identity unknown")
                || error.contains("unable to auto-detect email")
            {
                return Err(
                    "Git commit needs an Author Name and Email. Fill them in the Git Rebranding section and try again."
                        .to_owned(),
                );
            } else {
                return Err(error);
            }
        }
    }
    let mut summary = format!("Initialized fresh Git repository on branch '{branch}'");
    if !remote.is_empty() {
        summary.push_str(&format!(" with origin '{remote}'"));
    }
    summary.push('.');
    Ok(GitRebrandOutcome {
        mode: GitMode::FreshInit,
        summary,
        warnings,
    })
}

fn apply_rewrite_history(
    target_dir: &Path,
    cfg: &GitConfig,
    rules: &GitRuleSet,
    cancel: &AtomicBool,
) -> Result<GitRebrandOutcome, String> {
    let git_dir = target_dir.join(".git");
    if !git_dir.exists() {
        return Err(
            "No .git repository found in the target folder. Use 'Fresh Git repo' to initialize a new repository."
                .to_owned(),
        );
    }
    let old_branch = run_git(target_dir, &["rev-parse", "--abbrev-ref", "HEAD"])
        .unwrap_or_else(|_| "main".to_owned())
        .trim()
        .to_owned();
    let old_remotes = detect_git(target_dir).remotes;

    // Export full Git history using standard git fast-export (no Python / filter-repo required).
    let mut export_child = git_command()
        .arg("-C")
        .arg(target_dir)
        .args(["fast-export", "--all", "--signed-tags=strip"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Could not start git fast-export: {error}"))?;
    let mut export_bytes = Vec::new();
    if let Some(mut stdout) = export_child.stdout.take() {
        stdout
            .read_to_end(&mut export_bytes)
            .map_err(|error| format!("Could not read git fast-export output: {error}"))?;
    }
    let export_status = export_child
        .wait_with_output()
        .map_err(|error| format!("git fast-export wait failed: {error}"))?;
    if !export_status.status.success() {
        let stderr = String::from_utf8_lossy(&export_status.stderr);
        return Err(format!("git fast-export failed: {}", stderr.trim()));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Git history rewrite cancelled.".to_owned());
    }

    let (rewritten, stats) = transform_fast_export_stream(&export_bytes, cfg, rules)?;

    let parent = target_dir
        .parent()
        .ok_or("Target folder has no parent directory for temporary Git rewrite.")?;
    let temp_bare = parent.join(format!(
        ".m7scan-git-rewrite-{}",
        std::process::id()
            ^ std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos()
    ));
    fs::create_dir(&temp_bare)
        .map_err(|error| format!("Could not create temp Git dir: {error}"))?;
    let import_result = (|| -> Result<(), String> {
        run_git(&temp_bare, &["init", "--bare"])?;
        let mut import_child = git_command()
            .arg("-C")
            .arg(&temp_bare)
            .args(["fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("Could not start git fast-import: {error}"))?;
        if let Some(mut stdin) = import_child.stdin.take() {
            stdin
                .write_all(&rewritten)
                .map_err(|error| format!("Could not feed git fast-import: {error}"))?;
        }
        let import_out = import_child
            .wait_with_output()
            .map_err(|error| format!("git fast-import wait failed: {error}"))?;
        if !import_out.status.success() {
            let stderr = String::from_utf8_lossy(&import_out.stderr);
            return Err(format!("git fast-import failed: {}", stderr.trim()));
        }
        // Make it a normal (non-bare) .git directory before moving into target_dir.
        run_git(&temp_bare, &["config", "core.bare", "false"])?;
        let target_branch = if old_branch != "HEAD" && !old_branch.is_empty() {
            if cfg.rewrite_refs {
                let candidate = rules.apply(&old_branch).0;
                if is_valid_branch(&candidate) {
                    candidate
                } else {
                    old_branch.clone()
                }
            } else {
                old_branch.clone()
            }
        } else {
            "main".to_owned()
        };
        let _ = run_git(
            &temp_bare,
            &[
                "symbolic-ref",
                "HEAD",
                &format!("refs/heads/{target_branch}"),
            ],
        );
        // Copy and update remotes.
        for (remote_name, url) in &old_remotes {
            let new_url = if remote_name == "origin" && !cfg.remote_origin.trim().is_empty() {
                cfg.remote_origin.trim().to_owned()
            } else if cfg.replace_remote_urls {
                rules.apply(url).0
            } else {
                url.clone()
            };
            run_git(&temp_bare, &["remote", "add", remote_name, &new_url])?;
        }
        if !cfg.remote_origin.trim().is_empty()
            && !old_remotes.iter().any(|(name, _)| name == "origin")
        {
            run_git(
                &temp_bare,
                &["remote", "add", "origin", cfg.remote_origin.trim()],
            )?;
        }
        if !cfg.author_name.trim().is_empty() {
            run_git(&temp_bare, &["config", "user.name", cfg.author_name.trim()])?;
        }
        if !cfg.author_email.trim().is_empty() {
            run_git(
                &temp_bare,
                &["config", "user.email", cfg.author_email.trim()],
            )?;
        }
        Ok(())
    })();
    if let Err(error) = import_result {
        let _ = clear_readonly_and_remove(&temp_bare);
        return Err(error);
    }

    clear_readonly_and_remove(&git_dir)?;
    fs::rename(&temp_bare, &git_dir).map_err(|error| {
        let _ = clear_readonly_and_remove(&temp_bare);
        format!("Could not install rewritten .git folder: {error}")
    })?;
    // Refresh index to match current working tree without modifying working tree files.
    let _ = run_git(target_dir, &["reset", "--mixed", "HEAD"]);

    let summary = format!(
        "Rewrote Git metadata: {} commit/tag messages, {} author/committer entries, {} branch/tag refs updated.",
        stats.messages_updated, stats.identities_updated, stats.refs_updated
    );
    let warnings = vec![
        "Historical commit snapshots keep their original file contents; use 'Fresh Git repo' for guaranteed zero leftovers across history."
            .to_owned(),
    ];
    Ok(GitRebrandOutcome {
        mode: GitMode::RewriteHistory,
        summary,
        warnings,
    })
}

#[derive(Default)]
struct RewriteStats {
    messages_updated: usize,
    identities_updated: usize,
    refs_updated: usize,
}

fn transform_fast_export_stream(
    input: &[u8],
    cfg: &GitConfig,
    rules: &GitRuleSet,
) -> Result<(Vec<u8>, RewriteStats), String> {
    let mut out = Vec::with_capacity(input.len());
    let mut stats = RewriteStats::default();
    let mut pos = 0usize;
    let mut expect_message_data = false;

    while pos < input.len() {
        let line_end = input[pos..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(input.len(), |rel| pos + rel);
        let line = &input[pos..line_end];
        let has_nl = line_end < input.len();
        pos = if has_nl { line_end + 1 } else { line_end };

        if let Some(size_bytes) = line.strip_prefix(b"data ") {
            let size_str = std::str::from_utf8(size_bytes)
                .map_err(|_| "Invalid git fast-export data length.")?
                .trim();
            let size: usize = size_str
                .parse()
                .map_err(|_| format!("Invalid git fast-export data length: {size_str}"))?;
            if pos + size > input.len() {
                return Err("Truncated git fast-export stream.".to_owned());
            }
            let payload = &input[pos..pos + size];
            pos += size;
            let trailing_nl = input.get(pos) == Some(&b'\n');
            if trailing_nl {
                pos += 1;
            }
            if expect_message_data
                && cfg.rewrite_messages
                && let Ok(text) = std::str::from_utf8(payload)
            {
                let (updated, hits) = rules.apply(text);
                if hits > 0 {
                    stats.messages_updated += 1;
                }
                let bytes = updated.as_bytes();
                out.extend_from_slice(format!("data {}\n", bytes.len()).as_bytes());
                out.extend_from_slice(bytes);
                if trailing_nl {
                    out.push(b'\n');
                }
                expect_message_data = false;
                continue;
            }
            out.extend_from_slice(line);
            if has_nl {
                out.push(b'\n');
            }
            out.extend_from_slice(payload);
            if trailing_nl {
                out.push(b'\n');
            }
            expect_message_data = false;
            continue;
        }

        if let Some(ref_bytes) = line.strip_prefix(b"commit ") {
            expect_message_data = false;
            let ref_name = String::from_utf8_lossy(ref_bytes);
            let new_ref = rewrite_ref_name(&ref_name, cfg, rules, &mut stats);
            out.extend_from_slice(format!("commit {new_ref}").as_bytes());
        } else if let Some(ref_bytes) = line.strip_prefix(b"reset ") {
            expect_message_data = false;
            let ref_name = String::from_utf8_lossy(ref_bytes);
            let new_ref = rewrite_ref_name(&ref_name, cfg, rules, &mut stats);
            out.extend_from_slice(format!("reset {new_ref}").as_bytes());
        } else if let Some(tag_bytes) = line.strip_prefix(b"tag ") {
            expect_message_data = false;
            let tag_name = String::from_utf8_lossy(tag_bytes);
            let new_tag = if cfg.rewrite_refs {
                let candidate = rules.apply(&tag_name).0;
                if candidate != tag_name && is_valid_ref(&format!("refs/tags/{candidate}")) {
                    stats.refs_updated += 1;
                    candidate
                } else {
                    tag_name.into_owned()
                }
            } else {
                tag_name.into_owned()
            };
            out.extend_from_slice(format!("tag {new_tag}").as_bytes());
        } else if let Some(rest) = line.strip_prefix(b"author ") {
            let rewritten = rewrite_identity_line("author", rest, cfg, rules, &mut stats);
            out.extend_from_slice(rewritten.as_bytes());
            expect_message_data = false;
        } else if let Some(rest) = line.strip_prefix(b"committer ") {
            let rewritten = rewrite_identity_line("committer", rest, cfg, rules, &mut stats);
            out.extend_from_slice(rewritten.as_bytes());
            expect_message_data = true;
        } else if let Some(rest) = line.strip_prefix(b"tagger ") {
            let rewritten = rewrite_identity_line("tagger", rest, cfg, rules, &mut stats);
            out.extend_from_slice(rewritten.as_bytes());
            expect_message_data = true;
        } else {
            if line.starts_with(b"blob")
                || line.starts_with(b"M ")
                || line.starts_with(b"D ")
                || line.starts_with(b"R ")
                || line.starts_with(b"C ")
            {
                expect_message_data = false;
            }
            out.extend_from_slice(line);
        }
        if has_nl {
            out.push(b'\n');
        }
    }
    Ok((out, stats))
}

fn rewrite_ref_name(
    full_ref: &str,
    cfg: &GitConfig,
    rules: &GitRuleSet,
    stats: &mut RewriteStats,
) -> String {
    if !cfg.rewrite_refs {
        return full_ref.to_owned();
    }
    let rewritten = if let Some(branch) = full_ref.strip_prefix("refs/heads/") {
        let candidate = rules.apply(branch).0;
        format!("refs/heads/{candidate}")
    } else if let Some(tag) = full_ref.strip_prefix("refs/tags/") {
        let candidate = rules.apply(tag).0;
        format!("refs/tags/{candidate}")
    } else {
        return full_ref.to_owned();
    };
    if rewritten != full_ref && is_valid_ref(&rewritten) {
        stats.refs_updated += 1;
        rewritten
    } else {
        full_ref.to_owned()
    }
}

fn rewrite_identity_line(
    keyword: &str,
    rest: &[u8],
    cfg: &GitConfig,
    rules: &GitRuleSet,
    stats: &mut RewriteStats,
) -> String {
    let text = String::from_utf8_lossy(rest);
    let Some(lt) = text.rfind('<') else {
        return format!("{keyword} {text}");
    };
    let Some(gt_rel) = text[lt..].find('>') else {
        return format!("{keyword} {text}");
    };
    let gt = lt + gt_rel;
    let old_name = text[..lt].trim_end();
    let old_email = &text[lt + 1..gt];
    let suffix = &text[gt + 1..];

    let new_name = if !cfg.author_name.trim().is_empty() {
        cfg.author_name.trim().to_owned()
    } else {
        rules.apply(old_name).0
    };
    let new_email = if !cfg.author_email.trim().is_empty() {
        cfg.author_email.trim().to_owned()
    } else {
        rules.apply(old_email).0
    };
    if new_name != old_name || new_email != old_email {
        stats.identities_updated += 1;
    }
    if new_name.is_empty() {
        format!("{keyword} <{new_email}>{suffix}")
    } else {
        format!("{keyword} {new_name} <{new_email}>{suffix}")
    }
}

fn is_valid_branch(name: &str) -> bool {
    !name.is_empty()
        && git_command()
            .args(["check-ref-format", "--branch", name])
            .output()
            .is_ok_and(|out| out.status.success())
}

fn is_valid_ref(full_ref: &str) -> bool {
    git_command()
        .args(["check-ref-format", full_ref])
        .output()
        .is_ok_and(|out| out.status.success())
}

pub fn audit_git_leftovers(repo_dir: &Path, rules: &GitRuleSet) -> Vec<GitLeftover> {
    let mut leftovers = Vec::new();
    if !repo_dir.join(".git").exists() {
        return leftovers;
    }
    if !git_command()
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        return leftovers;
    }
    if let Ok(out) = run_git(repo_dir, &["remote", "-v"]) {
        let mut seen = BTreeSet::new();
        for line in out.lines() {
            if seen.insert(line.to_owned())
                && let Some(term) = rules.first_match(line)
            {
                leftovers.push(GitLeftover {
                    kind: "remote".to_owned(),
                    value: line.to_owned(),
                    matched_term: term,
                });
            }
        }
    }
    if let Ok(out) = run_git(
        repo_dir,
        &["for-each-ref", "--format=%(refname)", "refs/heads"],
    ) {
        for line in out.lines() {
            let branch = line.strip_prefix("refs/heads/").unwrap_or(line);
            if let Some(term) = rules.first_match(branch) {
                leftovers.push(GitLeftover {
                    kind: "branch".to_owned(),
                    value: branch.to_owned(),
                    matched_term: term,
                });
            }
        }
    }
    if let Ok(out) = run_git(
        repo_dir,
        &["for-each-ref", "--format=%(refname)", "refs/tags"],
    ) {
        for line in out.lines() {
            let tag = line.strip_prefix("refs/tags/").unwrap_or(line);
            if let Some(term) = rules.first_match(tag) {
                leftovers.push(GitLeftover {
                    kind: "tag".to_owned(),
                    value: tag.to_owned(),
                    matched_term: term,
                });
            }
        }
    }
    if let Ok(out) = run_git(
        repo_dir,
        &["log", "--all", "-n", "2000", "--format=%h\t%an <%ae>\t%s"],
    ) {
        let mut seen_authors = BTreeSet::new();
        for line in out.lines() {
            let mut parts = line.splitn(3, '\t');
            let (Some(hash), Some(author), Some(subject)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if seen_authors.insert(author.to_owned())
                && let Some(term) = rules.first_match(author)
            {
                leftovers.push(GitLeftover {
                    kind: "author".to_owned(),
                    value: author.to_owned(),
                    matched_term: term,
                });
            }
            if let Some(term) = rules.first_match(subject) {
                leftovers.push(GitLeftover {
                    kind: "commit_message".to_owned(),
                    value: format!("{hash}: {subject}"),
                    matched_term: term,
                });
            }
            if leftovers.len() >= 100 {
                break;
            }
        }
    }
    leftovers
}

pub(crate) fn clear_readonly_recursive(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_file() {
        clear_readonly_file(path, &meta);
        return;
    }
    if meta.is_dir() && !crate::scanner::is_reparse_point(&meta) {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                clear_readonly_recursive(&entry.path());
            }
        }
        clear_readonly_file(path, &meta);
    }
}

fn clear_readonly_file(path: &Path, meta: &fs::Metadata) {
    #[cfg(windows)]
    {
        let mut perms = meta.permissions();
        if perms.readonly() {
            // Windows read-only attribute is cleared before temp directory removal.
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, meta);
    }
}

pub(crate) fn clear_readonly_and_remove(path: &Path) -> Result<(), String> {
    clear_readonly_recursive(path);
    fs::remove_dir_all(path)
        .map_err(|error| format!("Could not remove {}: {error}", path.display()))
}

fn apply_text_rule(
    text: &str,
    find: &str,
    replace: &str,
    case_sensitive: bool,
    preserve_case: bool,
    whole_word: bool,
) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut search_at = 0usize;
    let mut count = 0usize;
    while search_at < text.len() {
        let Some((rel_s, rel_e)) =
            brand_rules::find_next_match(&text[search_at..], find, case_sensitive)
        else {
            break;
        };
        let start = search_at + rel_s;
        let end = search_at + rel_e;
        if whole_word && !brand_rules::is_word_boundary_match(text, start, end) {
            search_at = end.max(start + 1);
            continue;
        }
        out.push_str(&text[cursor..start]);
        let replacement = if preserve_case && !case_sensitive {
            brand_rules::apply_case_template(&text[start..end], replace)
        } else {
            replace.to_owned()
        };
        out.push_str(&replacement);
        cursor = end;
        search_at = end.max(start + 1);
        count += 1;
    }
    if count == 0 {
        (text.to_owned(), 0)
    } else {
        out.push_str(&text[cursor..]);
        (out, count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("m7scan-git-{label}-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn make_sample_repo(dir: &Path) {
        fs::write(dir.join("README.md"), b"hello xyz\n").unwrap();
        run_git(dir, &["init", "-b", "main"]).unwrap();
        run_git(dir, &["config", "user.name", "abc dev"]).unwrap();
        run_git(dir, &["config", "user.email", "dev@abc.test"]).unwrap();
        run_git(
            dir,
            &["remote", "add", "origin", "https://github.com/abc/abc.git"],
        )
        .unwrap();
        run_git(dir, &["add", "-A"]).unwrap();
        run_git(dir, &["commit", "-m", "Initial abc release"]).unwrap();
        run_git(dir, &["branch", "feat/abc-init"]).unwrap();
        run_git(dir, &["tag", "v1-abc"]).unwrap();
    }

    #[test]
    fn fresh_init_leaves_zero_git_leftovers() {
        let dir = temp_dir("fresh");
        make_sample_repo(&dir);
        let cfg = GitConfig {
            mode: GitMode::FreshInit,
            branch: "main".into(),
            author_name: "xyz owner".into(),
            author_email: "owner@xyz.test".into(),
            commit_message: "Initial xyz commit".into(),
            remote_origin: "https://github.com/xyz/xyz.git".into(),
            ..Default::default()
        };
        let rules = GitRuleSet {
            pairs: vec![("abc".into(), "xyz".into())],
            case_sensitive: false,
            preserve_case: true,
            whole_word: false,
        };
        let outcome = apply_git_rebrand(&dir, &cfg, &rules, &AtomicBool::new(false))
            .unwrap()
            .unwrap();
        assert_eq!(outcome.mode, GitMode::FreshInit);
        assert!(audit_git_leftovers(&dir, &rules).is_empty());
        let log = run_git(&dir, &["log", "--format=%an <%ae> %s"]).unwrap();
        assert!(log.contains("xyz owner <owner@xyz.test> Initial xyz commit"));
        let _ = clear_readonly_and_remove(&dir);
    }

    #[test]
    fn rewrite_history_updates_messages_authors_refs_and_remotes() {
        let dir = temp_dir("rewrite");
        make_sample_repo(&dir);
        let cfg = GitConfig {
            mode: GitMode::RewriteHistory,
            author_name: "xyz owner".into(),
            author_email: "owner@xyz.test".into(),
            replace_remote_urls: true,
            rewrite_messages: true,
            rewrite_refs: true,
            ..Default::default()
        };
        let rules = GitRuleSet {
            pairs: vec![("abc".into(), "xyz".into())],
            case_sensitive: false,
            preserve_case: true,
            whole_word: false,
        };
        let outcome = apply_git_rebrand(&dir, &cfg, &rules, &AtomicBool::new(false))
            .unwrap()
            .unwrap();
        assert_eq!(outcome.mode, GitMode::RewriteHistory);
        assert!(audit_git_leftovers(&dir, &rules).is_empty());
        let branches = run_git(&dir, &["branch", "-a"]).unwrap();
        assert!(branches.contains("feat/xyz-init"));
        let tags = run_git(&dir, &["tag"]).unwrap();
        assert!(tags.contains("v1-xyz"));
        let remotes = run_git(&dir, &["remote", "-v"]).unwrap();
        assert!(remotes.contains("https://github.com/xyz/xyz.git"));
        run_git(&dir, &["fsck", "--full"]).unwrap();
        let _ = clear_readonly_and_remove(&dir);
    }
}
