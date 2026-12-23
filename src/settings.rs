use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Supported scanner resolutions in DPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ScanDpi {
    Dpi150,
    Dpi300,
    #[default]
    Dpi600,
}

impl ScanDpi {
    pub fn as_u32(self) -> u32 {
        match self {
            Self::Dpi150 => 150,
            Self::Dpi300 => 300,
            Self::Dpi600 => 600,
        }
    }
}

/// Supported scanner colour modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ScanColorMode {
    Color,
    #[default]
    Grayscale,
}

impl ScanColorMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Color => "Colour",
            Self::Grayscale => "Grayscale",
        }
    }
}

/// Automatic post-scan enhancement preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DocumentPreset {
    #[default]
    BankPassbook,
    NormalDoc,
    None,
}

impl DocumentPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::BankPassbook => "Bank Passbook",
            Self::NormalDoc => "Normal Doc",
            Self::None => "Off",
        }
    }
}

/// Supported paper sizes for printing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PaperSize {
    #[default]
    A4,
    Letter,
}

impl PaperSize {
    pub fn label(self) -> &'static str {
        match self {
            Self::A4 => "A4",
            Self::Letter => "Letter",
        }
    }
}

/// Print colour mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PrintColorMode {
    Color,
    #[default]
    BlackAndWhite,
}

/// Print quality preset mapped to Windows `dmPrintQuality`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PrintQuality {
    Draft,
    #[default]
    Normal,
    High,
}

impl PrintQuality {
    pub fn label(self) -> &'static str {
        match self {
            Self::Draft => "Draft",
            Self::Normal => "Normal",
            Self::High => "High",
        }
    }
}

/// How the scanned page is scaled onto the physical paper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PrintScaling {
    #[default]
    FitToPage,
    ActualSize,
}

impl PrintScaling {
    pub fn label(self) -> &'static str {
        match self {
            Self::FitToPage => "Fit to Page",
            Self::ActualSize => "Actual Size",
        }
    }
}

fn default_copies() -> u16 {
    1
}

fn default_true() -> bool {
    true
}

/// Persistent user settings saved between sessions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub last_scanner_id: Option<String>,
    pub last_printer_name: Option<String>,
    #[serde(default)]
    pub scan_dpi: ScanDpi,
    #[serde(default)]
    pub scan_color: ScanColorMode,
    #[serde(default)]
    pub document_preset: DocumentPreset,
    #[serde(default = "default_copies")]
    pub print_copies: u16,
    #[serde(default)]
    pub paper_size: PaperSize,
    #[serde(default)]
    pub print_color: PrintColorMode,
    #[serde(default)]
    pub print_quality: PrintQuality,
    #[serde(default)]
    pub print_scaling: PrintScaling,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            last_scanner_id: None,
            last_printer_name: None,
            scan_dpi: ScanDpi::default(),
            scan_color: ScanColorMode::default(),
            document_preset: DocumentPreset::default(),
            print_copies: 1,
            paper_size: PaperSize::default(),
            print_color: PrintColorMode::default(),
            print_quality: PrintQuality::default(),
            print_scaling: PrintScaling::default(),
            auto_check_updates: true,
        }
    }
}

impl AppSettings {
    fn settings_path() -> Option<PathBuf> {
        ProjectDirs::from("com", "AnyPrint", "AnyPrint")
            .map(|dirs| dirs.config_dir().join("settings.json"))
    }

    /// Loads saved settings from disk, falling back to defaults if missing or unreadable.
    pub fn load() -> Self {
        let Some(path) = Self::settings_path() else {
            return Self::default();
        };
        let Ok(contents) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&contents).unwrap_or_default()
    }

    /// Saves settings to disk, ignoring non-fatal I/O errors.
    pub fn save(&self) {
        let Some(path) = Self::settings_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }
}
