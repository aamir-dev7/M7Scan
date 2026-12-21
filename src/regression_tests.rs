use crate::{audit, folder_export, scanner};
use std::{
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::{SystemTime, UNIX_EPOCH},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "m7scan-test-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn options() -> scanner::ScanOptions {
    scanner::ScanOptions {
        find: "Maple".into(),
        replace: "Birch".into(),
        include_urls: true,
        max_file_size_mib: 128,
        ..Default::default()
    }
}

fn preview(source: &Path, options: scanner::ScanOptions) -> scanner::ScanSummary {
    scanner::scan_inputs(
        vec![source.to_owned()],
        options,
        Arc::new(AtomicBool::new(false)),
        crossbeam_channel::unbounded().0,
    )
    .unwrap()
}

fn export(
    plan: folder_export::FolderExportPlan,
    destination: &Path,
    cancelled: bool,
) -> Result<folder_export::FolderExportResult, String> {
    let (sender, receiver) = crossbeam_channel::unbounded();
    folder_export::export_folder(
        plan,
        destination.to_owned(),
        Arc::new(AtomicBool::new(cancelled)),
        sender,
    );
    receiver
        .into_iter()
        .find_map(|event| match event {
            folder_export::FolderExportEvent::Finished(result) => Some(result),
            _ => None,
        })
        .unwrap()
}

fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn tar(bytes: &[u8]) -> Vec<u8> {
    let mut writer = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(bytes.len() as u64);
    writer.append_data(&mut header, "notes.txt", bytes).unwrap();
    writer.into_inner().unwrap()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    writer.write_all(bytes).unwrap();
    writer.finish().unwrap()
}

#[test]
fn folder_export_and_coverage() {
    let fixture = Fixture::new("export");
    let source = fixture.0.join("Maple input");
    fs::create_dir_all(source.join("Maple-excluded")).unwrap();
    fs::write(source.join("Maple-excluded/Maple.txt"), b"Maple").unwrap();
    let input = source.join("Maple-code.txt");
    let original = b"https://example.test/Maple http://example.test/Maple Maple";
    fs::write(&input, original).unwrap();
    fs::write(source.join("files.zip"), zip(&[("notes.txt", b"Maple")])).unwrap();
    fs::write(source.join("files.tar"), tar(b"Maple")).unwrap();
    fs::write(source.join("files.tar.gz"), gzip(&tar(b"Maple"))).unwrap();
    fs::write(source.join("log.gz"), gzip(b"Maple")).unwrap();
    fs::write(source.join("invalid.zip"), b"not an archive").unwrap();
    let mut options = options();
    options.protected_links.https = true;
    options
        .additional_rules
        .push(("Birch".into(), "Cedar".into()));
    options
        .excluded_paths
        .insert(source.join("Maple-excluded").canonicalize().unwrap());
    let summary = preview(&source, options.clone());
    assert_eq!(summary.matched_files.len(), 5);
    assert_eq!(summary.match_count, 12);
    assert_eq!(summary.skipped_count, 1);
    let plan = folder_export::FolderExportPlan::from_summary(&summary, options.clone()).unwrap();
    let destination = fixture.0.join("Output");
    fs::create_dir(&destination).unwrap();
    assert!(export(plan.clone(), &fixture.0, false).is_err());
    let result = export(plan.clone(), &destination, false).unwrap();
    let after = &result.output_path;
    assert_eq!(after.file_name().unwrap(), "Maple input");
    assert!(export(plan, &destination, false).is_err());
    assert_eq!(fs::read(&input).unwrap(), original);
    assert_eq!(
        fs::read(after.join("Maple-excluded/Maple.txt")).unwrap(),
        b"Maple"
    );
    assert_eq!(
        fs::read(after.join("Cedar-code.txt")).unwrap(),
        b"https://example.test/Maple http://example.test/Cedar Cedar"
    );
    for archive in ["files.zip", "files.tar", "files.tar.gz", "log.gz"] {
        let bytes = fs::read(after.join(archive)).unwrap();
        let mut check = options.clone();
        check.find = "Cedar".into();
        check.additional_rules.clear();
        assert_eq!(
            scanner::apply_file_rules(Path::new(archive), &bytes, &check)
                .unwrap()
                .1,
            1
        );
    }
    let check = audit::verify(
        after.clone(),
        options.clone(),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!((check.hits, check.name_hits, check.skipped), (2, 2, 1));
    assert!(audit::save_report(&input, &summary, &options, Some(&check)).is_err());
    assert_eq!(fs::read(&input).unwrap(), original);
    let report = fixture.0.join("report.json");
    audit::save_report(&report, &summary, &options, Some(&check)).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(report).unwrap()).unwrap()["export_verification"]
            ["content_matches"],
        2
    );
}

#[test]
fn unsafe_stale_and_cancelled_exports_leave_no_output() {
    let fixture = Fixture::new("staging");
    let source = fixture.0.join("Input");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("Maple.txt"), b"Maple").unwrap();
    fs::write(source.join("Birch.txt"), b"other").unwrap();
    let options = options();
    let plan = folder_export::FolderExportPlan::from_summary(
        &preview(&source, options.clone()),
        options.clone(),
    )
    .unwrap();
    assert!(export(plan.clone(), &source, false).is_err());
    let destination = fixture.0.join("Output");
    fs::create_dir(&destination).unwrap();
    assert!(export(plan.clone(), &destination, true).is_err());
    assert!(export(plan.clone(), &destination, false).is_err());
    fs::remove_file(source.join("Birch.txt")).unwrap();
    fs::write(source.join("Maple.txt"), b"Other").unwrap();
    assert!(export(plan, &destination, false).is_err());
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    assert_eq!(fs::read(source.join("Maple.txt")).unwrap(), b"Other");
}

#[test]
fn office_preserves_markup_and_utf16_stays_utf16() {
    let xml = br#"<w:document xmlns:w="https://schemas.test/Maple"><w:r><w:t>Maple</w:t></w:r></w:document>"#;
    let office = zip(&[("word/document.xml", xml)]);
    let (after, hits) =
        scanner::apply_file_rules(Path::new("sample.docx"), &office, &options()).unwrap();
    assert_eq!(hits, 1);
    let mut output = String::new();
    zip::ZipArchive::new(Cursor::new(after))
        .unwrap()
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert!(output.contains("https://schemas.test/Maple"));
    assert!(output.contains("<w:t>Birch</w:t>"));
    let encode = |value: &str| {
        [0xff, 0xfe]
            .into_iter()
            .chain(value.encode_utf16().flat_map(u16::to_le_bytes))
            .collect::<Vec<_>>()
    };
    let (output, hits) =
        scanner::apply_file_rules(Path::new("text.txt"), &encode("MAPLE\r\n"), &options()).unwrap();
    assert_eq!((output, hits), (encode("Birch\r\n"), 1));
}

#[cfg(windows)]
#[test]
fn export_preserves_windows_download_marker() {
    let fixture = Fixture::new("download-mark");
    let source = fixture.0.join("Input");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("notes.txt"), b"Maple").unwrap();
    fs::write(source.join("other.txt"), b"unchanged").unwrap();
    let marker = b"[ZoneTransfer]\r\nZoneId=3\r\n";
    for name in ["notes.txt", "other.txt"] {
        fs::write(source.join(format!("{name}:Zone.Identifier")), marker).unwrap();
    }
    let options = options();
    let plan =
        folder_export::FolderExportPlan::from_summary(&preview(&source, options.clone()), options)
            .unwrap();
    let destination = fixture.0.join("Output");
    fs::create_dir(&destination).unwrap();
    let result = export(plan, &destination, false).unwrap();
    for name in ["notes.txt", "other.txt"] {
        assert_eq!(
            fs::read(result.output_path.join(format!("{name}:Zone.Identifier"))).unwrap(),
            marker
        );
    }
}

fn apply_same(
    plan: folder_export::FolderExportPlan,
) -> Result<folder_export::FolderExportResult, String> {
    let (tx, rx) = crossbeam_channel::unbounded();
    folder_export::apply_in_same_folder(plan, Arc::new(AtomicBool::new(false)), tx);
    rx.into_iter()
        .find_map(|event| match event {
            folder_export::FolderExportEvent::Finished(result) => Some(result),
            _ => None,
        })
        .unwrap()
}

#[test]
fn in_place_preserves_root_and_retains_originals() {
    let fixture = Fixture::new("in-place");
    let source = fixture.0.join("Maple source");
    fs::create_dir_all(source.join("Maple sub")).unwrap();
    fs::write(source.join("Maple sub/Maple.txt"), b"Maple").unwrap();
    fs::write(source.join("Maple excluded.txt"), b"Maple").unwrap();
    let mut options = options();
    options
        .excluded_paths
        .insert(source.join("Maple excluded.txt").canonicalize().unwrap());
    let plan =
        folder_export::FolderExportPlan::from_summary(&preview(&source, options.clone()), options)
            .unwrap();
    let result = apply_same(plan).unwrap();
    assert_eq!(result.output_path, source.canonicalize().unwrap());
    assert_eq!((result.changed_files, result.renamed_paths), (1, 2));
    assert_eq!(
        fs::read(source.join("Birch sub/Birch.txt")).unwrap(),
        b"Birch"
    );
    assert_eq!(
        fs::read(source.join("Maple excluded.txt")).unwrap(),
        b"Maple"
    );
    let recovery = result.recovery_path.unwrap();
    assert_eq!(
        fs::read(recovery.join("original/Maple sub/Maple.txt")).unwrap(),
        b"Maple"
    );
    assert!(recovery.join("recovery.json").is_file());
}

#[test]
fn in_place_conflicts_and_stale_previews_leave_source_intact() {
    let fixture = Fixture::new("in-place-conflict");
    let source = fixture.0.join("Source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("Maple.txt"), b"Maple").unwrap();
    let options = options();
    let plan =
        folder_export::FolderExportPlan::from_summary(&preview(&source, options.clone()), options)
            .unwrap();
    fs::write(source.join("Birch.txt"), b"existing").unwrap();
    assert!(apply_same(plan.clone()).is_err());
    assert_eq!(fs::read(source.join("Maple.txt")).unwrap(), b"Maple");
    assert_eq!(fs::read(source.join("Birch.txt")).unwrap(), b"existing");
    fs::remove_file(source.join("Birch.txt")).unwrap();
    fs::write(source.join("Maple.txt"), b"Other").unwrap();
    assert!(apply_same(plan).is_err());
    assert_eq!(fs::read(source.join("Maple.txt")).unwrap(), b"Other");
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
}

#[test]
fn preserve_case_whole_word_and_unicode_case_folding() {
    let fixture = Fixture::new("smart-rules");
    let source = fixture.0.join("src");
    fs::create_dir(&source).unwrap();
    let sample = source.join("app.txt");
    fs::write(
        &sample,
        "abc ABC Abc abacus my_abc_app my-abc-app Café".as_bytes(),
    )
    .unwrap();
    let opts = scanner::ScanOptions {
        find: "abc".into(),
        replace: "xyz".into(),
        preserve_case: true,
        whole_word: true,
        include_urls: true,
        max_file_size_mib: 128,
        ..Default::default()
    };
    let (out, hits) =
        scanner::apply_file_rules(&sample, &fs::read(&sample).unwrap(), &opts).unwrap();
    assert_eq!(hits, 4);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "xyz XYZ Xyz abacus my_abc_app my-xyz-app Café"
    );

    let unicode_opts = scanner::ScanOptions {
        find: "café".into(),
        replace: "tea".into(),
        preserve_case: true,
        include_urls: true,
        max_file_size_mib: 128,
        ..Default::default()
    };
    let (u_out, u_hits) =
        scanner::apply_file_rules(&sample, "Café CAFÉ".as_bytes(), &unicode_opts).unwrap();
    assert_eq!(u_hits, 2);
    assert_eq!(String::from_utf8(u_out).unwrap(), "Tea TEA");
}

#[test]
fn license_protection_and_binary_leftover_probe() {
    let fixture = Fixture::new("license-bin");
    let source = fixture.0.join("repo");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("LICENSE"), b"Copyright abc").unwrap();
    fs::write(source.join("NOTICE.md"), b"Notice abc").unwrap();
    fs::write(source.join("app.txt"), b"Hello abc").unwrap();
    let mut bin = vec![0u8, 0x7f, 0x45, 0x4c, 0x46, 0x00, 0x00];
    bin.extend_from_slice(b"abc-embedded-string");
    fs::write(source.join("logo.png"), &bin).unwrap();

    let opts = scanner::ScanOptions {
        find: "abc".into(),
        replace: "xyz".into(),
        include_urls: true,
        protect_license_files: true,
        detect_binary_leftovers: true,
        max_file_size_mib: 128,
        ..Default::default()
    };
    let summary = preview(&source, opts);
    assert_eq!(summary.matched_files.len(), 1);
    assert!(
        summary
            .skipped_examples
            .iter()
            .any(|s| s.path == "LICENSE" && s.category == scanner::SkipCategory::LicenseProtected)
    );
    assert!(summary.skipped_examples.iter().any(|s| s.path == "NOTICE.md" && s.category == scanner::SkipCategory::LicenseProtected));
    let bin_skip = summary
        .skipped_examples
        .iter()
        .find(|s| s.path.ends_with("logo.png"))
        .unwrap();
    assert!(bin_skip.contains_find_term);
    assert!(bin_skip.is_branding_asset);
}

#[test]
fn relative_office_link_not_blocked_by_other_scheme_protection() {
    let xml = br#"<w:document><w:hyperlink href="docs/abc.html">abc</w:hyperlink><w:hyperlink href="ftp://abc.test/file">x</w:hyperlink></w:document>"#;
    let office = zip(&[("word/document.xml", xml)]);
    let mut opts = options();
    opts.find = "abc".into();
    opts.replace = "xyz".into();
    opts.protected_links.other = true;
    let (after, hits) =
        scanner::apply_file_rules(Path::new("sample.docx"), &office, &opts).unwrap();
    assert_eq!(hits, 2);
    let mut output = String::new();
    zip::ZipArchive::new(Cursor::new(after))
        .unwrap()
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert!(output.contains("href=\"docs/xyz.html\""));
    assert!(output.contains("href=\"ftp://abc.test/file\""));
}

#[test]
fn archive_preview_generates_example() {
    let fixture = Fixture::new("arch-preview");
    let source = fixture.0.join("src");
    fs::create_dir(&source).unwrap();
    fs::write(
        source.join("bundle.zip"),
        zip(&[("notes.txt", b"Hello Maple world")]),
    )
    .unwrap();
    let summary = preview(&source, options());
    assert_eq!(summary.match_count, 1);
    assert_eq!(summary.examples.len(), 1);
    assert!(summary.examples[0].path.contains("bundle.zip :: notes.txt"));
    assert!(summary.examples[0].after.contains("Birch"));
}

#[test]
fn preset_round_trip_and_readonly_cleanup() {
    let fixture = Fixture::new("preset");
    let preset_path = fixture.0.join("brand.m7scan-preset.json");
    let p = crate::preset::RebrandPreset {
        find: "abc".into(),
        replace: "xyz".into(),
        auto_expand_variants: true,
        protect_license_files: true,
        git_mode: crate::git_rebrand::GitMode::FreshInit,
        ..Default::default()
    };
    crate::preset::save_preset(&preset_path, &p).unwrap();
    let loaded = crate::preset::load_preset(&preset_path).unwrap();
    assert_eq!(loaded.find, "abc");
    assert_eq!(loaded.replace, "xyz");
    assert!(loaded.auto_expand_variants);
    assert!(loaded.protect_license_files);
    assert_eq!(loaded.git_mode, crate::git_rebrand::GitMode::FreshInit);

    let ro_dir = fixture.0.join("ro");
    fs::create_dir(&ro_dir).unwrap();
    let ro_file = ro_dir.join("pack.idx");
    fs::write(&ro_file, b"readonly").unwrap();
    let mut perms = fs::metadata(&ro_file).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro_file, perms).unwrap();
    crate::git_rebrand::clear_readonly_and_remove(&ro_dir).unwrap();
    assert!(!ro_dir.exists());
}

#[test]
fn git_fresh_init_export_and_in_place_restore() {
    let fixture = Fixture::new("git-e2e");
    let source = fixture.0.join("abc-repo");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("README.md"), b"# abc\n").unwrap();
    let run = |args: &[&str]| {
        let out = crate::git_rebrand::git_command()
            .arg("-C")
            .arg(&source)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "abc dev"]);
    run(&["config", "user.email", "dev@abc.test"]);
    run(&["remote", "add", "origin", "https://github.com/abc/abc.git"]);
    run(&["add", "-A"]);
    run(&["commit", "-m", "Initial abc"]);

    let opts = scanner::ScanOptions {
        find: "abc".into(),
        replace: "xyz".into(),
        preserve_case: true,
        include_urls: true,
        skip_git: true,
        protect_license_files: true,
        max_file_size_mib: 128,
        ..Default::default()
    };
    let git_cfg = crate::git_rebrand::GitConfig {
        mode: crate::git_rebrand::GitMode::FreshInit,
        branch: "main".into(),
        author_name: "xyz dev".into(),
        author_email: "dev@xyz.test".into(),
        commit_message: "Initial xyz".into(),
        remote_origin: "https://github.com/xyz/xyz.git".into(),
        ..Default::default()
    };
    let summary = preview(&source, opts.clone());
    let plan = folder_export::FolderExportPlan::from_summary_with_git(
        &summary,
        opts.clone(),
        git_cfg.clone(),
    )
    .unwrap();
    let dest = fixture.0.join("out");
    fs::create_dir(&dest).unwrap();
    let exported = export(plan.clone(), &dest, false).unwrap();
    assert!(exported.git_outcome.is_some());
    let check = audit::verify(
        exported.output_path.clone(),
        opts.clone(),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(check.total_leftovers(), 0);

    // Also test in-place + restore brings back original .git and README.md.
    let applied = apply_same(plan).unwrap();
    assert_eq!(
        fs::read_to_string(source.join("README.md")).unwrap(),
        "# xyz\n"
    );
    let recovery = applied.recovery_path.unwrap();
    folder_export::restore_in_same_folder(&recovery).unwrap();
    assert_eq!(
        fs::read_to_string(source.join("README.md")).unwrap(),
        "# abc\n"
    );
    let log = String::from_utf8(
        crate::git_rebrand::git_command()
            .arg("-C")
            .arg(&source)
            .args(["log", "--format=%s"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(log.contains("Initial abc"));
}
