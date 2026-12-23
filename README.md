<p align="center">
  <img src="assets/logo.png" alt="AnyPrint Logo" width="110" />
</p>

<h1 align="center">AnyPrint</h1>

<p align="center">
  <a href="https://github.com/satyakiabhijit/anyprint/actions/workflows/ci.yml"><img src="https://github.com/satyakiabhijit/anyprint/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/satyakiabhijit/anyprint/actions/workflows/release.yml"><img src="https://github.com/satyakiabhijit/anyprint/actions/workflows/release.yml/badge.svg" alt="Release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue.svg" alt="License: MIT" /></a>
</p>

<p align="center">
  A fast, simple, photocopy-style Windows desktop app built in Rust for Canon USB all-in-one printers (tested on the <strong>Canon PIXMA G2010</strong>). Scan from the flatbed glass, preview live edits, enhance documents or bank passbooks in one click, and print multiple copies or export multi-page PDFs.
</p>

<p align="center">
  <img src="assets/screenshot.png" alt="AnyPrint Windows 11 App Screenshot" width="900" />
</p>

---

## Download & Install (Windows 10 / 11)

1. Go to the [**Releases**](https://github.com/satyakiabhijit/anyprint/releases) page.
2. Download either:
   - **`AnyPrint-Setup-x64.exe`** *(Recommended)* — Double-click to install with Start Menu / Desktop shortcuts and clean Windows uninstaller.
   - **`AnyPrint-Windows-x64.zip`** — Portable version; extract and run `anyprint.exe` directly with no installation required.
3. Connect your Canon USB printer/scanner (e.g., Canon G2010) and make sure the Canon Windows driver is installed.

---

## Features

- **Auto-Detection**: Automatically discovers WIA scanners and Windows printers, prioritizing Canon USB devices.
- **Flatbed Scanning (WIA 2.0)**: Scan at `150`, `300`, or `600 DPI` in **Colour** or **Grayscale**, with a live modal progress bar.
- **Multi-Page Workflow**:
  - Click **`+ Add Page (Scan Next)`** to build multi-page documents from the flatbed.
  - Navigate pages with `<` / `>` buttons on either side of the preview.
  - Start fresh anytime with the **`+`** button above **Home** in the left rail (without auto-scanning).
- **One-Click Document Presets (`Bank Passbook` & `Normal Doc`)**:
  - **Bank Passbook**: Automatically rotates upright (`90° CW`), detects document boundaries, whitens paper cast, and darkens faint dot-matrix text while preserving stamps and photos.
  - **Normal Doc**: Gentle detailing and natural tonal enhancement across all parameters for standard A4/Letter documents, certificates, and receipts.
  - **Manual Tab**: Fine-tune **Brightness**, **Contrast**, **Black Point**, **Highlights**, **Sharpness**, **Colour Depth** (Xerox-style deep saturation), and **Warmth**, plus **Rotate**, interactive drag **Crop**, **Zoom/Pan**, **Reset**, and **Hold-to-Compare**.
- **Simple Photocopy Printing (Windows GDI)**:
  - Clean **Print Page** popup with **Copies (`1–99`)**, **All Pages / Current Page**, **Grayscale (B&W)** defaulted to save ink (or **Colour**), and collapsible **More Options** (**A4 / Letter**, **Draft / Normal / High**, **Fit to Page / Actual Size**).
- **Multi-Page PDF & PNG Support**:
  - **Drag & Drop Existing PDFs or Images** (`.pdf`, `.png`, `.jpg`, `.bmp`, `.tiff`) directly into the window (or use **File → Open PDF / Image...**) to preview, enhance, print, or combine pages.
  - Export all scanned or imported pages into a single multi-page PDF at exact physical DPI, or export PNGs.
- **Persistent Settings & Session History**: Remembers your last device and preferences in `%APPDATA%\AnyPrint\AnyPrint\settings.json`, plus a **Recent Scans** gallery for the current session.

---

## Building from Source

### Requirements
- Windows 10 or Windows 11 (x64)
- [Rust stable](https://rustup.rs/) (`x86_64-pc-windows-msvc`)

### Commands

```powershell
# Clone repository
git clone https://github.com/satyakiabhijit/anyprint.git
cd anyprint

# Run in development mode (dependencies are compiled with opt-level = 2 for fast previews)
cargo run

# Run tests & strict lints
cargo clippy --all-targets -- -D warnings
cargo test

# Build optimized release binary
cargo build --release
```

The standalone executable will be at `target\release\anyprint.exe`.

---

## Project Structure

```text
├── .github/workflows/   # CI checks & automated Windows installer/release builds
├── assets/              # App icons (icon.ico, icon.png)
├── installer/           # Inno Setup script (setup.iss) for Windows installer
├── build.rs             # Embeds Windows icon and version metadata into .exe
├── Cargo.toml
└── src/
    ├── main.rs          # Window startup & taskbar icon setup
    ├── error.rs         # Hardware & driver-friendly error messages
    ├── settings.rs      # Persistent user preferences
    ├── scanner.rs       # WIA 2.0 device discovery & flatbed scanning
    ├── printer.rs       # Windows Spooler & GDI multi-page printing
    ├── processing.rs    # Non-destructive image pipeline & unit tests
    ├── export.rs        # Multi-page PDF & PNG export
    └── ui.rs            # eframe/egui Windows 11 desktop UI
```

---

## Contributing

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) and our [Code of Conduct](CODE_OF_CONDUCT.md) before opening a pull request.

## License

Licensed under the [MIT License](LICENSE).
