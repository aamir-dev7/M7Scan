<div align="center">

<img src="assets/m7scan-social-preview.png" alt="M7Scan GitHub fork rebrand cover showing the app interface and product name replacement" width="100%">

# M7Scan

**Find and replace across a project folder. See every planned change before it is written.**

![Windows 10 and 11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?logo=windows&logoColor=white)
![License](https://img.shields.io/badge/License-MIT%20%7C%20Apache--2.0-555)

</div>

M7Scan is a Windows desktop find and replace tool for folders and software projects. A common use is rebranding a fork: replace the old product name with yours across the checked project tree, review the matches, then export a rebranded copy. It counts files and folders, lists extensions, and starts with every item selected. Untick anything you want to leave alone.

![Illustrated GitHub fork rebrand workflow: choose a project, replace its old name in M7Scan, review changes, then export or apply in the same folder](assets/repo-fork-rebrand-workflow.png)

## Choose what changes

**All Modify** searches every checked item, including file names, folder names, links, and supported archive contents. Use **Custom** when you need tighter control: include or exclude folders and extensions, skip names or file contents, choose how Git files are handled, and protect HTTP, HTTPS, or other supported links.

Before writing anything, M7Scan shows color-highlighted diffs, renamed paths, skipped files, and binary asset alerts. From there, click **Export Copy...** for a separate rebranded folder, or **Apply in Same Folder...** to update in place. In-place apply writes only changed files and keeps originals (including original `.git` when Git rebranding is used) in a sibling `.m7scan-recovery-*` folder so the change can be restored anytime—even after restarting M7Scan.

## Smart Repo Rebranding

- **Case-preserving replacement** (`abc` → `xyz`, `ABC` → `XYZ`, `Abc` → `Xyz`)
- **Auto-expand brand variants** (`PascalCase`, `camelCase`, `kebab-case`, `snake_case`, `SCREAMING_SNAKE_CASE`, `dot.case`, flat lower/upper) with toggleable preview chips
- **Whole-word matching** to avoid corrupting unrelated substrings (e.g., leaving `abacus` alone when replacing `abc`)
- **Safe Git rebranding** via `git.exe` (never corrupts raw `.git/` binaries):
  - **Leave Git untouched** (default)
  - **Fresh Git repo (Recommended):** cleanest and fastest for zero leftovers — replaces `.git` with a fresh repo, branch, author/email, optional `origin` URL, and initial commit
  - **Rewrite Git history (Advanced):** rewrites commit/tag messages, author/committer identities, branch/tag names, and remote URLs using `git fast-export` / `git fast-import`
- **License file protection** (on by default): protects `LICENSE*`, `LICENCE*`, `NOTICE*`, `COPYING*`, `PATENTS*`, and `UNLICENSE*`
- **Read-only binary leftover probe & branding asset alerts**: flags skipped executables/images containing matching ASCII or UTF-16 bytes so you know what to review manually
- **Zero-Leftover Audit & Presets**: inspect remaining content, path, binary, and Git leftovers right in the UI, save JSON audit reports, and save/load reusable `*.m7scan-preset.json` presets

## What M7Scan can edit

- Text files in UTF-8, UTF-16, and supported printable single-byte encodings
- Text inside ZIP, TAR, TAR.GZ, TGZ, and GZIP files
- Text in Word, Excel, and PowerPoint Open XML files (`.docx`, `.xlsx`, `.pptx`)
- File and folder names
- Literal text, with optional case-sensitive matching and ordered replacement rules

DLL, EXE, media, PDF, encrypted archives, old binary Office files, and unsupported encodings are skipped. M7Scan does not patch compiled binaries. A readable string inside a DLL is not enough to safely rewrite it; changing arbitrary bytes can damage the file or invalidate its signature.

The default per-file limit is 128 MiB; the scanner caps it at 512 MiB. Archive inputs and expanded entries are limited to 64 MiB. Symlinks and Windows reparse points are not followed. Git internals are skipped by default, and can be included from Custom options.

M7Scan matches literal text; it does not parse programming languages. Review the preview and run the project’s own build or checks after changing source code or configuration.

## Get M7Scan

Prebuilt Windows downloads (`M7Scan-v*-Setup-x64.exe` installer wizard, `M7Scan-v*-Portable-x64.exe` standalone app, and `SHA256SUMS.txt` checksums) are published automatically on [GitHub Releases](https://github.com/aamir-dev7/M7Scan/releases) for every tagged release. You can also build M7Scan from source using the commands below. Preview builds are unsigned, so Windows may show a publisher warning; check the release checksum before running a downloaded file.

## Build from source

Install the stable Rust MSVC toolchain and Windows SDK, then run these commands in PowerShell:

```powershell
cargo build --release --locked --target x86_64-pc-windows-msvc
cargo fmt --all -- --check
cargo clippy --locked --all-targets --target x86_64-pc-windows-msvc -- -D warnings
cargo test --locked --target x86_64-pc-windows-msvc
```

For 32-bit x86 or ARM64 builds, replace `x86_64-pc-windows-msvc` with `i686-pc-windows-msvc` or `aarch64-pc-windows-msvc`.

## Privacy

Files stay on your PC. Scanning, preview, replacement, and export run locally; M7Scan does not upload file contents, visit links it finds, or require an account.

## Contributing

Bug reports and focused changes are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request. For a security issue, see [SECURITY.md](SECURITY.md).

## License

M7Scan is available under the [MIT License](LICENSE-MIT) or [Apache License 2.0](LICENSE-APACHE), at your option.
