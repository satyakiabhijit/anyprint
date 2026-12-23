# Contributing to Scan & Print (anyprint)

Thank you for your interest in contributing to **Scan & Print**!

## Development Setup

### Prerequisites
- Windows 10 or Windows 11 (x64)
- [Rust (stable)](https://rustup.rs/) with the MSVC toolchain (`x86_64-pc-windows-msvc`)
- Optional: A USB WIA-compatible scanner/printer (tested with Canon PIXMA G2010)

### Build & Run Locally

```powershell
git clone https://github.com/satyakiabhijit/anyprint.git
cd anyprint
cargo run
```

## Quality Checks (Required Before Opening a PR)

All pull requests must pass formatting, Clippy (with zero warnings), and unit tests:

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Engineering Guidelines

1. **No `unwrap()` or `expect()` in production code**: `Cargo.toml` enforces `clippy::unwrap_used = "deny"` and `clippy::expect_used = "deny"`. Propagate errors cleanly with `AppError`.
2. **Keep the UI thread responsive**: All WIA scanning, image processing, PDF/PNG export, and GDI printing must run on background worker threads.
3. **Non-destructive editing**: Never mutate the original scanned `DynamicImage`; apply edits to a copy (proxy for live preview, full resolution for print/export).
4. **Document `unsafe` blocks**: Every Win32 COM / GDI FFI call must include a `// SAFETY:` comment explaining why invariants hold.
5. **Add unit tests**: Any new image-processing transform or export behavior should include deterministic unit tests.

## Pull Request Process

1. Fork the repository and create a feature branch from `main`.
2. Make focused, well-tested changes.
3. Verify `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` pass.
4. Open a pull request describing what changed, why, and how you tested it (including hardware model if applicable).
