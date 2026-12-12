# Contributing

Thanks for taking the time to improve M7Scan.

## Before opening an issue

Check whether the problem has already been reported. For a bug, include:

- Windows version and build number
- CPU architecture (x64, x86, or ARM64)
- Steps to reproduce
- What you expected and what happened
- A small sample project or text file, if it can be shared safely

Remove private files, credentials, and customer data from examples.

## Pull requests

Keep changes focused and explain the user-visible effect. For changes that affect replacement behavior, include a reproducible example and update the documentation.

Before opening a pull request, run these commands on Windows:

    cargo fmt --all -- --check
    cargo clippy --locked --all-targets --target x86_64-pc-windows-msvc -- -D warnings
    cargo test --locked --target x86_64-pc-windows-msvc

Please do not include build output from the target or dist folders.
