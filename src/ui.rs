use crate::error::AppError;
use crate::export::{save_pages_as_pdf, save_pages_as_png};
use crate::import::{import_file, is_supported_import_file, ImportedPage};
use crate::printer::{
    list_printers, pick_default_printer_index, print_pages, PrintJobRequest, PrinterDevice,
};
use crate::processing::{
    apply_edits, apply_geometry, auto_crop_document, compose_two_sided_page, make_preview_proxy,
    AadhaarOrientation, CropRect, EditParams, IdCardSize, PerspectiveQuad, Point2,
    TwoSideComposeOptions, TwoSidePreset,
};
use crate::scanner::{
    list_scanners, pick_default_scanner_index, scan_flatbed, ScanRequest, ScanResult, ScannerDevice,
};
use crate::settings::{
    AppSettings, DocumentPreset, PaperSize, PrintColorMode, PrintQuality, PrintScaling,
    ScanColorMode, ScanDpi,
};
use crate::updater::{
    check_for_updates, download_and_launch_update, ReleaseInfo, UpdateCheckOutcome, CURRENT_VERSION,
};
use eframe::egui;
use image::DynamicImage;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;

const PREVIEW_MAX_EDGE: u32 = 1000;

const BG_CANVAS: egui::Color32 = egui::Color32::from_rgb(243, 246, 251);
const BG_CARD: egui::Color32 = egui::Color32::WHITE;
const BORDER_SUBTLE: egui::Color32 = egui::Color32::from_rgb(223, 229, 238);
const ACCENT_BLUE: egui::Color32 = egui::Color32::from_rgb(22, 114, 230);
const ACCENT_BLUE_TINT: egui::Color32 = egui::Color32::from_rgb(235, 243, 254);
const ACCENT_GREEN: egui::Color32 = egui::Color32::from_rgb(24, 154, 76);
const TEXT_DARK: egui::Color32 = egui::Color32::from_rgb(28, 36, 48);
const TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(98, 108, 124);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdjustTab {
    Auto,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RailView {
    Workspace,
    Presets,
    Recent,
    Settings,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresetKind {
    IdCardTwoSide,
    BigAadhaarColumns,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanTarget {
    ReplaceDocument,
    AppendPage,
    PresetSlot1,
    PresetSlot2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrintScope {
    AllPages,
    CurrentPage,
}

#[derive(Debug, Clone)]
enum UpdateState {
    Idle,
    Checking,
    UpToDate { current_version: String },
    Available(ReleaseInfo),
    Downloading(String),
    Error(String),
}

struct ScannedPage {
    original_image: Arc<DynamicImage>,
    preview_proxy: Arc<DynamicImage>,
    dpi: u32,
    edit_params: EditParams,
    edit_generation: u64,
    preview_texture: Option<egui::TextureHandle>,
    compare_texture: Option<egui::TextureHandle>,
}

struct RecentScanEntry {
    label: String,
    dpi: u32,
    image: Arc<DynamicImage>,
    thumbnail: egui::TextureHandle,
}

struct PresetSlot {
    image: Arc<DynamicImage>,
    dpi: u32,
    rotation_steps: u8,
    thumbnail: Option<egui::TextureHandle>,
    cropped_thumbnail: Option<egui::TextureHandle>,
    cropped_landscape_thumbnail: Option<egui::TextureHandle>,
    source_label: String,
}

enum WorkerEvent {
    DevicesDetected {
        scanners: Result<Vec<ScannerDevice>, AppError>,
        printers: Result<Vec<PrinterDevice>, AppError>,
    },
    ScanProgress {
        progress: f32,
        message: String,
    },
    ScanFinished {
        target: ScanTarget,
        result: Result<ScanResult, AppError>,
    },
    PrintProgress {
        progress: f32,
        message: String,
    },
    PrintFinished(Result<(), AppError>),
    SaveFinished(Result<String, AppError>),
    ImportProgress {
        progress: f32,
        message: String,
    },
    ImportFinished {
        target: ScanTarget,
        result: Result<Vec<ImportedPage>, AppError>,
    },
    PreviewReady {
        page_index: usize,
        generation: u64,
        edited_rgba: image::RgbaImage,
        original_rgba: image::RgbaImage,
    },
    UpdateChecked {
        silent: bool,
        result: Result<UpdateCheckOutcome, AppError>,
    },
    UpdateReadyToRestart {
        version: String,
        result: Result<(), AppError>,
    },
    PresetComposed(DynamicImage),
}

struct EditJob {
    page_index: usize,
    generation: u64,
    proxy: Arc<DynamicImage>,
    params: EditParams,
}

struct PillStyle {
    fill: egui::Color32,
    text_color: egui::Color32,
    stroke: egui::Stroke,
    height: f32,
}

pub struct AnyPrintApp {
    settings: AppSettings,
    scanners: Vec<ScannerDevice>,
    printers: Vec<PrinterDevice>,
    selected_scanner: Option<usize>,
    selected_printer: Option<usize>,

    detecting_devices: bool,
    scanning: bool,
    scan_progress: f32,
    scan_stage_text: String,
    printing: bool,
    print_progress: f32,
    saving: bool,
    importing: bool,
    import_progress: f32,
    import_stage_text: String,
    pending_drop_paths: Option<Vec<std::path::PathBuf>>,
    pending_startup_paths: Vec<std::path::PathBuf>,

    active_view: RailView,
    recent_scans: Vec<RecentScanEntry>,
    app_logo: Option<egui::TextureHandle>,

    pages: Vec<ScannedPage>,
    current_page: usize,
    adjust_tab: AdjustTab,
    processing_preview: bool,

    zoom_factor: Option<f32>,
    pan_offset: egui::Vec2,
    crop_mode: bool,
    crop_drag_start: Option<egui::Pos2>,
    crop_drag_current: Option<egui::Pos2>,
    quad_crop_mode: bool,
    editing_quad: PerspectiveQuad,
    quad_drag_corner: Option<usize>,
    quad_backup: (CropRect, Option<PerspectiveQuad>),

    show_print_dialog: bool,
    show_print_more_options: bool,
    print_scope: PrintScope,

    status_message: String,
    error_banner: Option<String>,
    update_state: UpdateState,

    preset_kind: PresetKind,
    preset_side1: Option<PresetSlot>,
    preset_side2: Option<PresetSlot>,
    preset_auto_crop: bool,
    preset_enhance: bool,
    preset_id_size: IdCardSize,
    preset_auto_landscape: bool,
    preset_aadhaar_orient: AadhaarOrientation,
    composing_preset: bool,

    event_tx: Sender<WorkerEvent>,
    event_rx: Receiver<WorkerEvent>,
    edit_tx: Sender<EditJob>,
}

impl AnyPrintApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup_paths: Vec<std::path::PathBuf>) -> Self {
        let mut visuals = egui::Visuals::light();
        visuals.panel_fill = BG_CANVAS;
        visuals.window_fill = BG_CARD;
        visuals.selection.bg_fill = ACCENT_BLUE;
        visuals.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT_BLUE);
        visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(10);
        visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(10);
        visuals.widgets.active.corner_radius = egui::CornerRadius::same(10);
        visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(248, 250, 253);
        visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER_SUBTLE);
        cc.egui_ctx.set_visuals(visuals);

        let settings = AppSettings::load();
        let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();
        let (edit_tx, edit_rx) = mpsc::channel::<EditJob>();

        let proc_event_tx = event_tx.clone();
        let proc_ctx = cc.egui_ctx.clone();
        thread::spawn(move || {
            while let Ok(mut job) = edit_rx.recv() {
                while let Ok(newer) = edit_rx.try_recv() {
                    if newer.page_index == job.page_index {
                        job = newer;
                    } else {
                        // Process the previous page's job before switching to another page.
                        let edited = apply_edits(&job.proxy, &job.params).to_rgba8();
                        let original = apply_geometry(&job.proxy, &job.params).to_rgba8();
                        let _ = proc_event_tx.send(WorkerEvent::PreviewReady {
                            page_index: job.page_index,
                            generation: job.generation,
                            edited_rgba: edited,
                            original_rgba: original,
                        });
                        job = newer;
                    }
                }
                let edited = apply_edits(&job.proxy, &job.params).to_rgba8();
                let original = apply_geometry(&job.proxy, &job.params).to_rgba8();
                let _ = proc_event_tx.send(WorkerEvent::PreviewReady {
                    page_index: job.page_index,
                    generation: job.generation,
                    edited_rgba: edited,
                    original_rgba: original,
                });
                proc_ctx.request_repaint();
            }
        });

        let app_logo = image::load_from_memory(include_bytes!("../assets/icon.png"))
            .ok()
            .map(|img| {
                let rgba = img.to_rgba8();
                let color_img = egui::ColorImage::from_rgba_unmultiplied(
                    [rgba.width() as usize, rgba.height() as usize],
                    rgba.as_raw(),
                );
                cc.egui_ctx
                    .load_texture("app_logo", color_img, egui::TextureOptions::LINEAR)
            });

        let mut app = Self {
            settings,
            scanners: Vec::new(),
            printers: Vec::new(),
            selected_scanner: None,
            selected_printer: None,
            detecting_devices: false,
            scanning: false,
            scan_progress: 0.0,
            scan_stage_text: String::new(),
            printing: false,
            print_progress: 0.0,
            saving: false,
            importing: false,
            import_progress: 0.0,
            import_stage_text: String::new(),
            pending_drop_paths: None,
            pending_startup_paths: startup_paths,
            active_view: RailView::Workspace,
            recent_scans: Vec::new(),
            app_logo,
            pages: Vec::new(),
            current_page: 0,
            adjust_tab: AdjustTab::Auto,
            processing_preview: false,
            zoom_factor: None,
            pan_offset: egui::Vec2::ZERO,
            crop_mode: false,
            crop_drag_start: None,
            crop_drag_current: None,
            quad_crop_mode: false,
            editing_quad: PerspectiveQuad::default(),
            quad_drag_corner: None,
            quad_backup: (CropRect::default(), None),
            show_print_dialog: false,
            show_print_more_options: false,
            print_scope: PrintScope::AllPages,
            status_message: "Detecting scanner and printer...".to_owned(),
            error_banner: None,
            update_state: UpdateState::Idle,
            preset_kind: PresetKind::IdCardTwoSide,
            preset_side1: None,
            preset_side2: None,
            preset_auto_crop: true,
            preset_enhance: true,
            preset_id_size: IdCardSize::Standard,
            preset_auto_landscape: true,
            preset_aadhaar_orient: AadhaarOrientation::Auto,
            composing_preset: false,
            event_tx,
            event_rx,
            edit_tx,
        };
        app.refresh_devices(cc.egui_ctx.clone());
        if app.settings.auto_check_updates {
            app.start_update_check(cc.egui_ctx.clone(), true);
        }
        app
    }

    fn start_update_check(&mut self, ctx: egui::Context, silent: bool) {
        if matches!(
            self.update_state,
            UpdateState::Checking | UpdateState::Downloading(_)
        ) {
            return;
        }
        self.update_state = UpdateState::Checking;
        if !silent {
            self.status_message = "Checking GitHub for updates...".to_owned();
        }
        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let result = check_for_updates();
            let _ = tx.send(WorkerEvent::UpdateChecked { silent, result });
            ctx.request_repaint();
        });
    }

    fn start_update_install(&mut self, ctx: egui::Context, release: ReleaseInfo) {
        if matches!(self.update_state, UpdateState::Downloading(_)) {
            return;
        }
        let version = release.tag_name.clone();
        self.update_state = UpdateState::Downloading(version.clone());
        self.status_message = format!("Downloading update {version}...");
        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let result = download_and_launch_update(&release);
            let _ = tx.send(WorkerEvent::UpdateReadyToRestart { version, result });
            ctx.request_repaint();
        });
    }

    fn is_hardware_busy(&self) -> bool {
        self.detecting_devices
            || self.scanning
            || self.printing
            || self.saving
            || self.importing
            || self.composing_preset
    }

    fn make_preset_slot(
        ctx: &egui::Context,
        slot_id: &str,
        image: Arc<DynamicImage>,
        dpi: u32,
        rotation_steps: u8,
        source_label: String,
    ) -> PresetSlot {
        let proxy = make_preview_proxy(&image, 360);
        let oriented = apply_geometry(
            &proxy,
            &EditParams {
                rotation_steps,
                ..Default::default()
            },
        )
        .to_rgba8();
        let color_img = egui::ColorImage::from_rgba_unmultiplied(
            [oriented.width() as usize, oriented.height() as usize],
            oriented.as_raw(),
        );
        let tex = ctx.load_texture(
            format!("preset_slot_{slot_id}_{rotation_steps}"),
            color_img,
            egui::TextureOptions::LINEAR,
        );

        let detected_crop = auto_crop_document(&proxy, rotation_steps);
        let cropped_dyn = apply_geometry(
            &proxy,
            &EditParams {
                rotation_steps,
                crop: detected_crop,
                ..Default::default()
            },
        );
        let cropped = cropped_dyn.to_rgba8();
        let cropped_color = egui::ColorImage::from_rgba_unmultiplied(
            [cropped.width() as usize, cropped.height() as usize],
            cropped.as_raw(),
        );
        let cropped_tex = ctx.load_texture(
            format!("preset_slot_crop_{slot_id}_{rotation_steps}"),
            cropped_color,
            egui::TextureOptions::LINEAR,
        );

        let cropped_landscape_tex = if cropped_dyn.height() > cropped_dyn.width() {
            let rotated = cropped_dyn.rotate90().to_rgba8();
            let lc = egui::ColorImage::from_rgba_unmultiplied(
                [rotated.width() as usize, rotated.height() as usize],
                rotated.as_raw(),
            );
            Some(ctx.load_texture(
                format!("preset_slot_crop_land_{slot_id}_{rotation_steps}"),
                lc,
                egui::TextureOptions::LINEAR,
            ))
        } else {
            None
        };

        PresetSlot {
            image,
            dpi,
            rotation_steps: rotation_steps % 4,
            thumbnail: Some(tex),
            cropped_thumbnail: Some(cropped_tex),
            cropped_landscape_thumbnail: cropped_landscape_tex,
            source_label,
        }
    }

    fn sync_presets_from_workspace_if_empty(&mut self, ctx: &egui::Context, force: bool) {
        if (force || self.preset_side1.is_none()) && !self.pages.is_empty() {
            let p1 = &self.pages[0];
            self.preset_side1 = Some(Self::make_preset_slot(
                ctx,
                "1",
                Arc::clone(&p1.original_image),
                p1.dpi,
                p1.edit_params.rotation_steps,
                format!("Workspace Page 1 ({} DPI)", p1.dpi),
            ));
        }
        if (force || self.preset_side2.is_none()) && self.pages.len() >= 2 {
            let p2 = &self.pages[1];
            self.preset_side2 = Some(Self::make_preset_slot(
                ctx,
                "2",
                Arc::clone(&p2.original_image),
                p2.dpi,
                p2.edit_params.rotation_steps,
                format!("Workspace Page 2 ({} DPI)", p2.dpi),
            ));
        }
    }

    fn open_preset_file_dialog(&mut self, ctx: egui::Context, target: ScanTarget) {
        if self.is_hardware_busy() {
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("Open Side Image or PDF")
            .add_filter(
                "PDF & Images",
                &["pdf", "png", "jpg", "jpeg", "bmp", "tif", "tiff"],
            )
            .pick_file()
        else {
            return;
        };
        self.start_import(ctx, vec![path], target);
    }

    fn start_preset_compose(&mut self, ctx: egui::Context) {
        if self.is_hardware_busy() {
            return;
        }
        let Some(s1) = &self.preset_side1 else {
            return;
        };
        let side1 = Arc::clone(&s1.image);
        let rot1 = s1.rotation_steps;
        let side2 = self.preset_side2.as_ref().map(|s| Arc::clone(&s.image));
        let rot2 = self.preset_side2.as_ref().map_or(0, |s| s.rotation_steps);

        let preset = match self.preset_kind {
            PresetKind::IdCardTwoSide => TwoSidePreset::IdCardTopMiddle {
                size: self.preset_id_size,
                auto_landscape: self.preset_auto_landscape,
            },
            PresetKind::BigAadhaarColumns => TwoSidePreset::AadhaarColumns {
                orientation: self.preset_aadhaar_orient,
            },
        };
        let opts = TwoSideComposeOptions {
            preset,
            auto_crop: self.preset_auto_crop,
            enhance: self.preset_enhance,
            side1_rotation_steps: rot1,
            side2_rotation_steps: rot2,
        };

        self.composing_preset = true;
        self.status_message = "Auto-cropping and combining sides onto A4...".to_owned();

        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let composed = compose_two_sided_page(&side1, side2.as_deref(), opts);
            let _ = tx.send(WorkerEvent::PresetComposed(composed));
            ctx.request_repaint();
        });
    }

    fn active_page(&self) -> Option<&ScannedPage> {
        self.pages.get(self.current_page)
    }

    fn refresh_devices(&mut self, ctx: egui::Context) {
        if self.is_hardware_busy() {
            return;
        }
        self.detecting_devices = true;
        self.error_banner = None;
        self.status_message = "Detecting Canon scanner and printer...".to_owned();

        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let scanners = list_scanners();
            let printers = list_printers();
            let _ = tx.send(WorkerEvent::DevicesDetected { scanners, printers });
            ctx.request_repaint();
        });
    }

    fn start_scan(&mut self, ctx: egui::Context, target: ScanTarget) {
        if self.is_hardware_busy() {
            return;
        }
        let Some(scanner) = self.selected_scanner.and_then(|i| self.scanners.get(i)) else {
            self.error_banner = Some(AppError::NoScannerFound.to_string());
            return;
        };

        if matches!(target, ScanTarget::ReplaceDocument | ScanTarget::AppendPage) {
            self.active_view = RailView::Workspace;
        }
        self.scanning = true;
        self.scan_progress = 0.03;
        self.scan_stage_text = "Connecting to scanner...".to_owned();
        self.error_banner = None;
        self.crop_mode = false;
        self.quad_crop_mode = false;
        self.quad_drag_corner = None;
        self.status_message = "Scanning page from flatbed...".to_owned();

        let req = ScanRequest {
            scanner_id: scanner.id.clone(),
            dpi: self.settings.scan_dpi,
            color_mode: self.settings.scan_color,
        };

        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let tx_prog = tx.clone();
            let ctx_prog = ctx.clone();
            let result = scan_flatbed(&req, move |progress, message| {
                let _ = tx_prog.send(WorkerEvent::ScanProgress {
                    progress,
                    message: message.to_owned(),
                });
                ctx_prog.request_repaint();
            });
            let _ = tx.send(WorkerEvent::ScanFinished { target, result });
            ctx.request_repaint();
        });
    }

    fn open_file_dialog(&mut self, ctx: egui::Context) {
        if self.is_hardware_busy() {
            return;
        }
        let Some(paths) = rfd::FileDialog::new()
            .set_title("Open PDF or Image")
            .add_filter(
                "PDF & Images",
                &["pdf", "png", "jpg", "jpeg", "bmp", "tif", "tiff"],
            )
            .add_filter("PDF Documents", &["pdf"])
            .add_filter("Images", &["png", "jpg", "jpeg", "bmp", "tif", "tiff"])
            .pick_files()
        else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        if self.pages.is_empty() {
            self.start_import(ctx, paths, ScanTarget::ReplaceDocument);
        } else {
            self.pending_drop_paths = Some(paths);
        }
    }

    fn start_import(
        &mut self,
        ctx: egui::Context,
        paths: Vec<std::path::PathBuf>,
        target: ScanTarget,
    ) {
        if self.is_hardware_busy() || paths.is_empty() {
            return;
        }
        if matches!(target, ScanTarget::ReplaceDocument | ScanTarget::AppendPage) {
            self.active_view = RailView::Workspace;
        }
        self.importing = true;
        self.import_progress = 0.03;
        self.import_stage_text = "Reading file...".to_owned();
        self.error_banner = None;
        self.crop_mode = false;
        self.quad_crop_mode = false;
        self.quad_drag_corner = None;
        self.status_message = "Importing PDF / image...".to_owned();

        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let total_files = paths.len();
            let mut all_pages = Vec::new();
            let mut err_out: Option<AppError> = None;

            for (file_idx, path) in paths.into_iter().enumerate() {
                let tx_prog = tx.clone();
                let ctx_prog = ctx.clone();
                let base = file_idx as f32 / total_files as f32;
                let span = 1.0 / total_files as f32;

                match import_file(&path, move |p, msg| {
                    let _ = tx_prog.send(WorkerEvent::ImportProgress {
                        progress: base + p * span,
                        message: msg.to_owned(),
                    });
                    ctx_prog.request_repaint();
                }) {
                    Ok(mut pages) => all_pages.append(&mut pages),
                    Err(e) => {
                        err_out = Some(e);
                        break;
                    }
                }
            }

            let result = match err_out {
                Some(e) => Err(e),
                None => Ok(all_pages),
            };
            let _ = tx.send(WorkerEvent::ImportFinished { target, result });
            ctx.request_repaint();
        });
    }

    fn open_print_dialog(&mut self) {
        // Always default to Grayscale (B&W) when opening the Print Page popup.
        self.settings.print_color = PrintColorMode::BlackAndWhite;
        self.show_print_more_options = false;
        self.print_scope = PrintScope::AllPages;
        self.show_print_dialog = true;
    }

    fn start_print(&mut self, ctx: egui::Context) {
        if self.is_hardware_busy() || self.pages.is_empty() {
            return;
        }
        let Some(printer) = self.selected_printer.and_then(|i| self.printers.get(i)) else {
            self.error_banner = Some(AppError::NoPrinterFound.to_string());
            return;
        };

        let jobs: Vec<(Arc<DynamicImage>, EditParams, u32)> = match self.print_scope {
            PrintScope::AllPages => self
                .pages
                .iter()
                .map(|p| (Arc::clone(&p.original_image), p.edit_params.clone(), p.dpi))
                .collect(),
            PrintScope::CurrentPage => self
                .active_page()
                .map(|p| vec![(Arc::clone(&p.original_image), p.edit_params.clone(), p.dpi)])
                .unwrap_or_default(),
        };
        if jobs.is_empty() {
            return;
        }

        self.printing = true;
        self.print_progress = 0.04;
        self.error_banner = None;
        self.status_message = "Preparing full-resolution print...".to_owned();

        let req = PrintJobRequest {
            printer_name: printer.name.clone(),
            copies: self.settings.print_copies.clamp(1, 99),
            paper_size: self.settings.paper_size,
            color_mode: self.settings.print_color,
            quality: self.settings.print_quality,
            scaling: self.settings.print_scaling,
        };

        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let total = jobs.len();
            let mut rendered = Vec::with_capacity(total);
            for (idx, (orig, params, dpi)) in jobs.into_iter().enumerate() {
                let _ = tx.send(WorkerEvent::PrintProgress {
                    progress: 0.04 + (idx as f32 / total as f32) * 0.12,
                    message: format!("Processing page {} of {}...", idx + 1, total),
                });
                ctx.request_repaint();
                rendered.push((apply_edits(&orig, &params), dpi));
            }

            let tx_prog = tx.clone();
            let ctx_prog = ctx.clone();
            let result = print_pages(&rendered, &req, move |progress, message| {
                let _ = tx_prog.send(WorkerEvent::PrintProgress {
                    progress: 0.16 + progress * 0.84,
                    message: message.to_owned(),
                });
                ctx_prog.request_repaint();
            });
            let _ = tx.send(WorkerEvent::PrintFinished(result));
            ctx.request_repaint();
        });
    }

    fn start_save(&mut self, ctx: egui::Context) {
        if self.is_hardware_busy() || self.pages.is_empty() {
            return;
        }

        let default_name = if self.pages.len() > 1 {
            "scanned-document.pdf"
        } else {
            "scanned-page.pdf"
        };

        let Some(path) = rfd::FileDialog::new()
            .set_title("Save Scanned Pages")
            .set_file_name(default_name)
            .add_filter("PDF Document", &["pdf"])
            .add_filter("PNG Image", &["png"])
            .save_file()
        else {
            return;
        };

        self.saving = true;
        self.error_banner = None;
        self.status_message = "Saving full-resolution file...".to_owned();

        let jobs: Vec<(Arc<DynamicImage>, EditParams, u32)> = self
            .pages
            .iter()
            .map(|p| (Arc::clone(&p.original_image), p.edit_params.clone(), p.dpi))
            .collect();

        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let rendered: Vec<(DynamicImage, u32)> = jobs
                .into_iter()
                .map(|(orig, params, dpi)| (apply_edits(&orig, &params), dpi))
                .collect();

            let is_png = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("png"))
                .unwrap_or(false);

            let res = if is_png {
                let imgs: Vec<DynamicImage> = rendered.into_iter().map(|(img, _)| img).collect();
                save_pages_as_png(&imgs, &path).map(|paths| {
                    if paths.len() == 1 {
                        format!("Saved to {}", paths[0].display())
                    } else {
                        format!("Saved {} PNG pages.", paths.len())
                    }
                })
            } else {
                save_pages_as_pdf(&rendered, &path)
                    .map(|()| format!("Saved {} page(s) to {}", rendered.len(), path.display()))
            };

            let _ = tx.send(WorkerEvent::SaveFinished(res));
            ctx.request_repaint();
        });
    }

    fn build_scanned_page(&self, image: Arc<DynamicImage>, dpi: u32) -> ScannedPage {
        let proxy = Arc::new(make_preview_proxy(&image, PREVIEW_MAX_EDGE));
        let edit_params = Self::preset_params_for(&image, self.settings.document_preset);

        ScannedPage {
            original_image: image,
            preview_proxy: proxy,
            dpi,
            edit_params,
            edit_generation: 0,
            preview_texture: None,
            compare_texture: None,
        }
    }

    fn preset_params_for(image: &DynamicImage, preset: DocumentPreset) -> EditParams {
        match preset {
            DocumentPreset::BankPassbook => {
                let mut p = EditParams::bank_passbook_preset();
                p.crop = auto_crop_document(image, p.rotation_steps);
                p
            }
            DocumentPreset::NormalDoc => {
                let mut p = EditParams::normal_doc_preset();
                p.crop = auto_crop_document(image, p.rotation_steps);
                p
            }
            DocumentPreset::None => EditParams::default(),
        }
    }

    fn queue_preview_update(&mut self, page_index: usize) {
        let Some(page) = self.pages.get_mut(page_index) else {
            return;
        };
        page.edit_generation = page.edit_generation.wrapping_add(1);
        self.processing_preview = true;
        let _ = self.edit_tx.send(EditJob {
            page_index,
            generation: page.edit_generation,
            proxy: Arc::clone(&page.preview_proxy),
            params: page.edit_params.clone(),
        });
    }

    fn apply_preset_to_current(&mut self, preset: DocumentPreset) {
        let idx = self.current_page;
        let Some(page) = self.pages.get_mut(idx) else {
            return;
        };
        page.edit_params = Self::preset_params_for(&page.original_image, preset);
        self.crop_mode = false;
        self.quad_crop_mode = false;
        self.quad_drag_corner = None;
        self.queue_preview_update(idx);
    }

    fn apply_auto_adjust(&mut self) {
        let preset = match self.settings.document_preset {
            DocumentPreset::None => DocumentPreset::NormalDoc,
            other => other,
        };
        self.apply_preset_to_current(preset);
    }

    fn enter_quad_crop_mode(&mut self) {
        let idx = self.current_page;
        let Some(page) = self.pages.get_mut(idx) else {
            return;
        };
        self.quad_backup = (page.edit_params.crop, page.edit_params.perspective_quad);

        let initial = if let Some(q) = page.edit_params.perspective_quad {
            q
        } else if !page.edit_params.crop.is_full() {
            PerspectiveQuad::from_crop_rect(page.edit_params.crop)
        } else {
            let auto = auto_crop_document(&page.original_image, page.edit_params.rotation_steps);
            if auto.is_full() {
                PerspectiveQuad::default()
            } else {
                PerspectiveQuad::from_crop_rect(auto)
            }
        };

        self.editing_quad = initial;
        page.edit_params.perspective_quad = None;
        page.edit_params.crop = CropRect::default();
        self.quad_crop_mode = true;
        self.crop_mode = false;
        self.quad_drag_corner = None;
        self.queue_preview_update(idx);
    }

    fn apply_quad_crop(&mut self) {
        let idx = self.current_page;
        if let Some(page) = self.pages.get_mut(idx) {
            page.edit_params.perspective_quad = Some(self.editing_quad);
            page.edit_params.crop = CropRect::default();
        }
        self.quad_crop_mode = false;
        self.quad_drag_corner = None;
        self.queue_preview_update(idx);
    }

    fn cancel_quad_crop(&mut self) {
        let idx = self.current_page;
        if let Some(page) = self.pages.get_mut(idx) {
            page.edit_params.crop = self.quad_backup.0;
            page.edit_params.perspective_quad = self.quad_backup.1;
        }
        self.quad_crop_mode = false;
        self.quad_drag_corner = None;
        self.queue_preview_update(idx);
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                WorkerEvent::DevicesDetected { scanners, printers } => {
                    self.detecting_devices = false;

                    let mut errors = Vec::new();
                    match scanners {
                        Ok(list) => {
                            self.selected_scanner = pick_default_scanner_index(
                                &list,
                                self.settings.last_scanner_id.as_deref(),
                            );
                            if list.is_empty() {
                                errors.push(AppError::NoScannerFound.to_string());
                            }
                            self.scanners = list;
                        }
                        Err(e) => {
                            self.scanners.clear();
                            self.selected_scanner = None;
                            errors.push(e.to_string());
                        }
                    }

                    match printers {
                        Ok(list) => {
                            self.selected_printer = pick_default_printer_index(
                                &list,
                                self.settings.last_printer_name.as_deref(),
                            );
                            if list.is_empty() {
                                errors.push(AppError::NoPrinterFound.to_string());
                            }
                            self.printers = list;
                        }
                        Err(e) => {
                            self.printers.clear();
                            self.selected_printer = None;
                            errors.push(e.to_string());
                        }
                    }

                    if errors.is_empty() {
                        self.error_banner = None;
                        let printer_name = self
                            .selected_printer
                            .and_then(|i| self.printers.get(i))
                            .map(|p| p.name.as_str())
                            .unwrap_or("Device");
                        self.status_message = format!("Ready • {printer_name} connected");
                    } else {
                        self.error_banner = Some(errors.join("\n"));
                        self.status_message = "Device check completed with warnings.".to_owned();
                    }

                    if !self.pending_startup_paths.is_empty() {
                        let paths = std::mem::take(&mut self.pending_startup_paths);
                        self.start_import(ctx.clone(), paths, ScanTarget::ReplaceDocument);
                    }
                }
                WorkerEvent::ScanProgress { progress, message } => {
                    self.scan_progress = progress.clamp(0.0, 1.0);
                    self.scan_stage_text = message.clone();
                    self.status_message = message;
                }
                WorkerEvent::ScanFinished { target, result } => {
                    self.scanning = false;
                    self.scan_progress = 0.0;
                    self.scan_stage_text.clear();

                    match result {
                        Ok(scan) => {
                            let w = scan.image.width();
                            let h = scan.image.height();
                            let dpi = scan.dpi;
                            let orig_arc = Arc::new(scan.image);

                            let thumb_img = make_preview_proxy(&orig_arc, 220).to_rgba8();
                            let thumb_color = egui::ColorImage::from_rgba_unmultiplied(
                                [thumb_img.width() as usize, thumb_img.height() as usize],
                                thumb_img.as_raw(),
                            );
                            let thumb_tex = ctx.load_texture(
                                format!("recent_{}", self.recent_scans.len()),
                                thumb_color,
                                egui::TextureOptions::LINEAR,
                            );
                            self.recent_scans.insert(
                                0,
                                RecentScanEntry {
                                    label: format!("Scan #{}", self.recent_scans.len() + 1),
                                    dpi,
                                    image: Arc::clone(&orig_arc),
                                    thumbnail: thumb_tex,
                                },
                            );
                            if self.recent_scans.len() > 10 {
                                self.recent_scans.pop();
                            }

                            match target {
                                ScanTarget::ReplaceDocument => {
                                    let new_page = self.build_scanned_page(orig_arc, dpi);
                                    self.pages.clear();
                                    self.pages.push(new_page);
                                    self.current_page = 0;
                                    self.zoom_factor = None;
                                    self.pan_offset = egui::Vec2::ZERO;
                                    self.crop_mode = false;
                                    self.quad_crop_mode = false;
                                    self.quad_drag_corner = None;
                                    self.status_message = format!(
                                        "Scanned Page {} ({w} × {h} px at {dpi} DPI)",
                                        self.current_page + 1
                                    );
                                    self.queue_preview_update(self.current_page);
                                }
                                ScanTarget::AppendPage => {
                                    let new_page = self.build_scanned_page(orig_arc, dpi);
                                    self.pages.push(new_page);
                                    self.current_page = self.pages.len() - 1;
                                    self.zoom_factor = None;
                                    self.pan_offset = egui::Vec2::ZERO;
                                    self.crop_mode = false;
                                    self.quad_crop_mode = false;
                                    self.quad_drag_corner = None;
                                    self.status_message = format!(
                                        "Scanned Page {} ({w} × {h} px at {dpi} DPI)",
                                        self.current_page + 1
                                    );
                                    self.queue_preview_update(self.current_page);
                                }
                                ScanTarget::PresetSlot1 => {
                                    self.preset_side1 = Some(Self::make_preset_slot(
                                        ctx,
                                        "1",
                                        orig_arc,
                                        dpi,
                                        0,
                                        format!("Scanned Front ({w} × {h} px)"),
                                    ));
                                    self.status_message =
                                        "Side 1 scanned. Now scan Side 2 or click Create Combined Page."
                                            .to_owned();
                                }
                                ScanTarget::PresetSlot2 => {
                                    self.preset_side2 = Some(Self::make_preset_slot(
                                        ctx,
                                        "2",
                                        orig_arc,
                                        dpi,
                                        0,
                                        format!("Scanned Back ({w} × {h} px)"),
                                    ));
                                    self.status_message =
                                        "Side 2 scanned. Click Create Combined A4 Page.".to_owned();
                                }
                            }
                            self.error_banner = None;
                        }
                        Err(e) => {
                            self.error_banner = Some(e.to_string());
                            self.status_message = "Scan failed.".to_owned();
                        }
                    }
                }
                WorkerEvent::PrintProgress { progress, message } => {
                    self.print_progress = progress.clamp(0.0, 1.0);
                    self.status_message = message;
                }
                WorkerEvent::PrintFinished(result) => {
                    self.printing = false;
                    self.print_progress = 0.0;
                    match result {
                        Ok(()) => {
                            self.error_banner = None;
                            self.status_message = format!(
                                "Print job sent ({} {}).",
                                self.settings.print_copies,
                                if self.settings.print_copies == 1 {
                                    "copy"
                                } else {
                                    "copies"
                                }
                            );
                        }
                        Err(e) => {
                            self.error_banner = Some(e.to_string());
                            self.status_message = "Print failed.".to_owned();
                        }
                    }
                }
                WorkerEvent::SaveFinished(result) => {
                    self.saving = false;
                    match result {
                        Ok(msg) => {
                            self.error_banner = None;
                            self.status_message = msg;
                        }
                        Err(e) => {
                            self.error_banner = Some(e.to_string());
                            self.status_message = "Save failed.".to_owned();
                        }
                    }
                }
                WorkerEvent::ImportProgress { progress, message } => {
                    self.import_progress = progress.clamp(0.0, 1.0);
                    self.import_stage_text = message.clone();
                    self.status_message = message;
                }
                WorkerEvent::ImportFinished { target, result } => {
                    self.importing = false;
                    self.import_progress = 0.0;
                    self.import_stage_text.clear();

                    match result {
                        Ok(imported_pages) if !imported_pages.is_empty() => {
                            let count = imported_pages.len();
                            match target {
                                ScanTarget::PresetSlot1 => {
                                    let mut iter = imported_pages.into_iter();
                                    if let Some(first) = iter.next() {
                                        let arc1 = Arc::new(first.image);
                                        self.preset_side1 = Some(Self::make_preset_slot(
                                            ctx,
                                            "1",
                                            arc1,
                                            first.dpi,
                                            0,
                                            format!("Loaded Page 1 ({} DPI)", first.dpi),
                                        ));
                                    }
                                    if self.preset_side2.is_none() {
                                        if let Some(second) = iter.next() {
                                            let arc2 = Arc::new(second.image);
                                            self.preset_side2 = Some(Self::make_preset_slot(
                                                ctx,
                                                "2",
                                                arc2,
                                                second.dpi,
                                                0,
                                                format!("Loaded Page 2 ({} DPI)", second.dpi),
                                            ));
                                        }
                                    }
                                    self.error_banner = None;
                                    self.status_message =
                                        "Loaded file into Preset Side 1.".to_owned();
                                }
                                ScanTarget::PresetSlot2 => {
                                    if let Some(first) = imported_pages.into_iter().next() {
                                        let arc2 = Arc::new(first.image);
                                        self.preset_side2 = Some(Self::make_preset_slot(
                                            ctx,
                                            "2",
                                            arc2,
                                            first.dpi,
                                            0,
                                            format!("Loaded Side 2 ({} DPI)", first.dpi),
                                        ));
                                    }
                                    self.error_banner = None;
                                    self.status_message =
                                        "Loaded file into Preset Side 2.".to_owned();
                                }
                                ScanTarget::ReplaceDocument | ScanTarget::AppendPage => {
                                    if target == ScanTarget::ReplaceDocument {
                                        self.pages.clear();
                                    }
                                    let first_new_idx = self.pages.len();

                                    for imported in imported_pages {
                                        let orig_arc = Arc::new(imported.image);
                                        let proxy = Arc::new(make_preview_proxy(
                                            &orig_arc,
                                            PREVIEW_MAX_EDGE,
                                        ));
                                        self.pages.push(ScannedPage {
                                            original_image: orig_arc,
                                            preview_proxy: proxy,
                                            dpi: imported.dpi,
                                            edit_params: EditParams::default(),
                                            edit_generation: 0,
                                            preview_texture: None,
                                            compare_texture: None,
                                        });
                                    }

                                    self.current_page = first_new_idx;
                                    self.zoom_factor = None;
                                    self.pan_offset = egui::Vec2::ZERO;
                                    self.crop_mode = false;
                                    self.quad_crop_mode = false;
                                    self.quad_drag_corner = None;
                                    self.error_banner = None;
                                    self.status_message = format!("Loaded {count} page(s).");

                                    for idx in first_new_idx..self.pages.len() {
                                        self.queue_preview_update(idx);
                                    }
                                }
                            }
                        }
                        Ok(_) => {
                            self.error_banner =
                                Some("No pages were found in the dropped file.".to_owned());
                            self.status_message = "Import failed.".to_owned();
                        }
                        Err(e) => {
                            self.error_banner = Some(e.to_string());
                            self.status_message = "Import failed.".to_owned();
                        }
                    }
                }
                WorkerEvent::PreviewReady {
                    page_index,
                    generation,
                    edited_rgba,
                    original_rgba,
                } => {
                    let Some(page) = self.pages.get_mut(page_index) else {
                        continue;
                    };
                    if page_index == self.current_page && generation == page.edit_generation {
                        self.processing_preview = false;
                    }
                    let edited_img = egui::ColorImage::from_rgba_unmultiplied(
                        [edited_rgba.width() as usize, edited_rgba.height() as usize],
                        edited_rgba.as_raw(),
                    );
                    page.preview_texture = Some(ctx.load_texture(
                        format!("scan_preview_{page_index}"),
                        edited_img,
                        egui::TextureOptions::LINEAR,
                    ));

                    let orig_img = egui::ColorImage::from_rgba_unmultiplied(
                        [
                            original_rgba.width() as usize,
                            original_rgba.height() as usize,
                        ],
                        original_rgba.as_raw(),
                    );
                    page.compare_texture = Some(ctx.load_texture(
                        format!("scan_compare_{page_index}"),
                        orig_img,
                        egui::TextureOptions::LINEAR,
                    ));
                }
                WorkerEvent::UpdateChecked { silent, result } => match result {
                    Ok(UpdateCheckOutcome::UpToDate { current_version }) => {
                        self.update_state = UpdateState::UpToDate {
                            current_version: current_version.clone(),
                        };
                        if !silent {
                            self.status_message =
                                format!("AnyPrint v{current_version} is up to date.");
                        }
                    }
                    Ok(UpdateCheckOutcome::Available(info)) => {
                        self.status_message =
                            format!("Update {} available in Default Settings.", info.tag_name);
                        self.update_state = UpdateState::Available(info);
                    }
                    Err(e) => {
                        if silent {
                            self.update_state = UpdateState::Idle;
                        } else {
                            let msg = e.to_string();
                            self.update_state = UpdateState::Error(msg);
                            self.status_message = "Update check failed.".to_owned();
                        }
                    }
                },
                WorkerEvent::UpdateReadyToRestart { version, result } => match result {
                    Ok(()) => {
                        self.status_message =
                            format!("Installing {version} and restarting AnyPrint...");
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    Err(e) => {
                        self.update_state = UpdateState::Error(e.to_string());
                        self.status_message = "Update download failed.".to_owned();
                    }
                },
                WorkerEvent::PresetComposed(composed) => {
                    self.composing_preset = false;
                    let orig_arc = Arc::new(composed);
                    let proxy = Arc::new(make_preview_proxy(&orig_arc, PREVIEW_MAX_EDGE));
                    self.pages.clear();
                    self.pages.push(ScannedPage {
                        original_image: orig_arc,
                        preview_proxy: proxy,
                        dpi: 300,
                        edit_params: EditParams::default(),
                        edit_generation: 0,
                        preview_texture: None,
                        compare_texture: None,
                    });
                    self.current_page = 0;
                    self.zoom_factor = None;
                    self.pan_offset = egui::Vec2::ZERO;
                    self.crop_mode = false;
                    self.quad_crop_mode = false;
                    self.quad_drag_corner = None;
                    self.error_banner = None;
                    self.active_view = RailView::Workspace;
                    self.queue_preview_update(0);
                    self.status_message =
                        "Combined 2-side A4 page created — ready to Print or Save.".to_owned();
                }
            }
        }
    }

    fn card_frame() -> egui::Frame {
        egui::Frame::new()
            .fill(BG_CARD)
            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(14.0)
            .inner_margin(egui::Margin::symmetric(12, 8))
    }

    fn pill_toggle(ui: &mut egui::Ui, selected: bool, label: &str, width: f32) -> bool {
        let fill = if selected { ACCENT_BLUE } else { BG_CARD };
        let stroke = if selected {
            egui::Stroke::new(1.0_f32, ACCENT_BLUE)
        } else {
            egui::Stroke::new(1.0_f32, BORDER_SUBTLE)
        };
        let text_color = if selected {
            egui::Color32::WHITE
        } else {
            TEXT_DARK
        };
        let btn = egui::Button::new(egui::RichText::new(label).color(text_color).strong())
            .fill(fill)
            .stroke(stroke)
            .corner_radius(16.0)
            .min_size(egui::vec2(width, 30.0));
        ui.add(btn).clicked()
    }

    fn pill_action_button(
        ui: &mut egui::Ui,
        enabled: bool,
        label: &str,
        style: PillStyle,
        icon: Option<fn(&egui::Painter, egui::Rect, egui::Color32)>,
    ) -> bool {
        let PillStyle {
            fill,
            text_color,
            stroke,
            height,
        } = style;
        let width = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(
            egui::vec2(width, height),
            if enabled {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            },
        );

        let actual_fill = if !enabled {
            fill.gamma_multiply(0.55)
        } else if resp.is_pointer_button_down_on() {
            fill.gamma_multiply(0.88)
        } else if resp.hovered() {
            if fill == BG_CARD {
                ACCENT_BLUE_TINT
            } else {
                fill.gamma_multiply(0.94)
            }
        } else {
            fill
        };

        let actual_fg = if enabled {
            text_color
        } else {
            text_color.gamma_multiply(0.75)
        };

        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same((height * 0.5) as u8),
            actual_fill,
        );
        if stroke.width > 0.0 {
            ui.painter().rect_stroke(
                rect,
                egui::CornerRadius::same((height * 0.5) as u8),
                stroke,
                egui::StrokeKind::Inside,
            );
        }

        let font = egui::FontId::proportional(14.0);
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_owned(), font, actual_fg);
        let icon_w = if icon.is_some() { 20.0 } else { 0.0 };
        let total_w = icon_w + galley.size().x;
        let start_x = rect.center().x - total_w * 0.5;

        if let Some(draw_icon) = icon {
            let icon_rect = egui::Rect::from_center_size(
                egui::pos2(start_x + 7.0, rect.center().y),
                egui::vec2(16.0, 16.0),
            );
            draw_icon(ui.painter(), icon_rect, actual_fg);
        }

        let text_pos = egui::pos2(start_x + icon_w, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(text_pos, galley, actual_fg);

        enabled && resp.clicked()
    }

    fn paint_presets_icon(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(1.7_f32, fg);
        painter.rect_stroke(
            egui::Rect::from_center_size(c, egui::vec2(17.0, 13.0)),
            2.5,
            s,
            egui::StrokeKind::Middle,
        );
        // Photo square on left of ID card
        painter.rect_stroke(
            egui::Rect::from_center_size(c + egui::vec2(-3.8, 0.0), egui::vec2(4.5, 5.5)),
            1.0,
            egui::Stroke::new(1.4_f32, fg),
            egui::StrokeKind::Middle,
        );
        // Text lines on right of ID card
        painter.line_segment([c + egui::vec2(0.5, -2.0), c + egui::vec2(5.5, -2.0)], s);
        painter.line_segment([c + egui::vec2(0.5, 1.8), c + egui::vec2(5.5, 1.8)], s);
    }

    fn paint_scan_icon(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(1.6_f32, fg);
        painter.rect_stroke(
            egui::Rect::from_center_size(c, egui::vec2(12.0, 12.0)),
            2.0,
            s,
            egui::StrokeKind::Middle,
        );
        painter.line_segment([c + egui::vec2(-6.0, 0.0), c + egui::vec2(6.0, 0.0)], s);
    }

    fn paint_download_icon(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(1.6_f32, fg);
        painter.line_segment([c + egui::vec2(0.0, -5.0), c + egui::vec2(0.0, 2.5)], s);
        painter.line_segment([c + egui::vec2(-3.5, -0.5), c + egui::vec2(0.0, 3.0)], s);
        painter.line_segment([c + egui::vec2(3.5, -0.5), c + egui::vec2(0.0, 3.0)], s);
        painter.line_segment([c + egui::vec2(-5.0, 5.5), c + egui::vec2(5.0, 5.5)], s);
    }

    fn paint_printer_badge(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let stroke = egui::Stroke::new(1.7_f32, fg);
        painter.rect_stroke(
            egui::Rect::from_center_size(c + egui::vec2(0.0, 1.0), egui::vec2(18.0, 10.0)),
            2.0,
            stroke,
            egui::StrokeKind::Middle,
        );
        painter.rect_stroke(
            egui::Rect::from_center_size(c + egui::vec2(0.0, -6.5), egui::vec2(11.0, 5.0)),
            1.0,
            stroke,
            egui::StrokeKind::Middle,
        );
        painter.rect_filled(
            egui::Rect::from_center_size(c + egui::vec2(0.0, 6.0), egui::vec2(10.0, 5.0)),
            1.0,
            BG_CARD,
        );
        painter.rect_stroke(
            egui::Rect::from_center_size(c + egui::vec2(0.0, 6.0), egui::vec2(10.0, 5.0)),
            1.0,
            stroke,
            egui::StrokeKind::Middle,
        );
    }

    fn paint_plus_icon(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(2.2_f32, fg);
        painter.line_segment([c + egui::vec2(-6.5, 0.0), c + egui::vec2(6.5, 0.0)], s);
        painter.line_segment([c + egui::vec2(0.0, -6.5), c + egui::vec2(0.0, 6.5)], s);
    }

    fn paint_chevron_left(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(2.2_f32, fg);
        painter.line_segment([c + egui::vec2(3.0, -6.5), c + egui::vec2(-3.5, 0.0)], s);
        painter.line_segment([c + egui::vec2(-3.5, 0.0), c + egui::vec2(3.0, 6.5)], s);
    }

    fn paint_chevron_right(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(2.2_f32, fg);
        painter.line_segment([c + egui::vec2(-3.0, -6.5), c + egui::vec2(3.5, 0.0)], s);
        painter.line_segment([c + egui::vec2(3.5, 0.0), c + egui::vec2(-3.0, 6.5)], s);
    }

    fn start_new_document(&mut self) {
        if self.is_hardware_busy() {
            return;
        }
        self.pages.clear();
        self.current_page = 0;
        self.zoom_factor = None;
        self.pan_offset = egui::Vec2::ZERO;
        self.crop_mode = false;
        self.quad_crop_mode = false;
        self.quad_drag_corner = None;
        self.error_banner = None;
        self.active_view = RailView::Workspace;
        self.status_message =
            "New document ready. Place Page 1 on the scanner and click Scan Page.".to_owned();
    }

    fn paint_home_icon(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(1.8_f32, fg);
        let roof = [
            c + egui::vec2(-8.0, -1.0),
            c + egui::vec2(0.0, -8.0),
            c + egui::vec2(8.0, -1.0),
        ];
        painter.line_segment([roof[0], roof[1]], s);
        painter.line_segment([roof[1], roof[2]], s);
        painter.rect_stroke(
            egui::Rect::from_min_max(c + egui::vec2(-6.0, -1.0), c + egui::vec2(6.0, 8.0)),
            1.5,
            s,
            egui::StrokeKind::Middle,
        );
    }

    fn paint_clock_icon(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(1.8_f32, fg);
        painter.circle_stroke(c, 8.0, s);
        painter.line_segment([c, c + egui::vec2(0.0, -4.5)], s);
        painter.line_segment([c, c + egui::vec2(3.5, 2.0)], s);
    }

    fn paint_settings_icon(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(1.8_f32, fg);
        painter.circle_stroke(c, 4.0, s);
        for i in 0..6 {
            let angle = (i as f32) * std::f32::consts::TAU / 6.0;
            let p1 = c + egui::vec2(angle.cos() * 5.8, angle.sin() * 5.8);
            let p2 = c + egui::vec2(angle.cos() * 8.5, angle.sin() * 8.5);
            painter.line_segment([p1, p2], s);
        }
    }

    fn paint_info_icon(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(1.8_f32, fg);
        painter.circle_stroke(c, 8.0, s);
        painter.circle_filled(c + egui::vec2(0.0, -3.5), 1.2, fg);
        painter.line_segment([c + egui::vec2(0.0, -0.5), c + egui::vec2(0.0, 4.5)], s);
    }

    fn paint_refresh_icon(painter: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
        let c = rect.center();
        let s = egui::Stroke::new(1.7_f32, fg);
        let r = 6.5_f32;
        let steps = 14;
        for i in 0..steps {
            let a0 = -0.3 + (i as f32 / steps as f32) * 4.8;
            let a1 = -0.3 + ((i + 1) as f32 / steps as f32) * 4.8;
            painter.line_segment(
                [
                    c + egui::vec2(a0.cos() * r, a0.sin() * r),
                    c + egui::vec2(a1.cos() * r, a1.sin() * r),
                ],
                s,
            );
        }
        let tip = c + egui::vec2(r - 0.5, -1.5);
        painter.line_segment([tip, tip + egui::vec2(-3.5, -2.5)], s);
        painter.line_segment([tip, tip + egui::vec2(2.0, -3.5)], s);
    }

    fn draw_menu_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("menu_bar")
            .frame(
                egui::Frame::new()
                    .fill(BG_CARD)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(egui::Margin::symmetric(12, 5)),
            )
            .show(ctx, |ui| {
                egui::menu::bar(ui, |ui| {
                    ui.menu_button("File", |ui| {
                        let can_scan = !self.is_hardware_busy() && self.selected_scanner.is_some();
                        if ui
                            .add_enabled(can_scan, egui::Button::new("Scan New Document"))
                            .clicked()
                        {
                            ui.close_menu();
                            self.start_scan(ctx.clone(), ScanTarget::ReplaceDocument);
                        }
                        if ui
                            .add_enabled(can_scan, egui::Button::new("Add Page (Scan Next)"))
                            .clicked()
                        {
                            ui.close_menu();
                            self.start_scan(ctx.clone(), ScanTarget::AppendPage);
                        }
                        if ui
                            .add_enabled(
                                !self.is_hardware_busy(),
                                egui::Button::new("Open PDF / Image..."),
                            )
                            .clicked()
                        {
                            ui.close_menu();
                            self.open_file_dialog(ctx.clone());
                        }
                        ui.separator();
                        if ui
                            .add_enabled(
                                !self.is_hardware_busy(),
                                egui::Button::new("Open PDF / Image..."),
                            )
                            .clicked()
                        {
                            ui.close_menu();
                            self.open_file_dialog(ctx.clone());
                        }
                        ui.separator();
                        let has_img = !self.pages.is_empty() && !self.is_hardware_busy();
                        if ui
                            .add_enabled(has_img, egui::Button::new("Print..."))
                            .clicked()
                        {
                            ui.close_menu();
                            self.open_print_dialog();
                        }
                        if ui
                            .add_enabled(has_img, egui::Button::new("Save as PDF / PNG..."))
                            .clicked()
                        {
                            ui.close_menu();
                            self.start_save(ctx.clone());
                        }
                        ui.separator();
                        if ui.button("Exit").clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });

                    ui.menu_button("Edit", |ui| {
                        let has_img = self.active_page().is_some();
                        ui.add_enabled_ui(has_img, |ui| {
                            if ui.button("Apply Auto Adjust").clicked() {
                                ui.close_menu();
                                self.apply_auto_adjust();
                            }
                            if ui.button("Auto Crop").clicked() {
                                ui.close_menu();
                                let idx = self.current_page;
                                if let Some(page) = self.pages.get_mut(idx) {
                                    page.edit_params.crop = auto_crop_document(
                                        &page.original_image,
                                        page.edit_params.rotation_steps,
                                    );
                                    self.queue_preview_update(idx);
                                }
                            }
                            if ui.button("Rotate Left 90 deg").clicked() {
                                ui.close_menu();
                                let idx = self.current_page;
                                if let Some(page) = self.pages.get_mut(idx) {
                                    page.edit_params.rotate_ccw();
                                    self.queue_preview_update(idx);
                                }
                            }
                            if ui.button("Rotate Right 90 deg").clicked() {
                                ui.close_menu();
                                let idx = self.current_page;
                                if let Some(page) = self.pages.get_mut(idx) {
                                    page.edit_params.rotate_cw();
                                    self.queue_preview_update(idx);
                                }
                            }
                            ui.separator();
                            if ui.button("Reset Current Page").clicked() {
                                ui.close_menu();
                                let idx = self.current_page;
                                if let Some(page) = self.pages.get_mut(idx) {
                                    page.edit_params = EditParams::default();
                                    self.queue_preview_update(idx);
                                }
                            }
                        });
                    });

                    ui.menu_button("View", |ui| {
                        if ui.button("Fit to Window").clicked() {
                            ui.close_menu();
                            self.zoom_factor = None;
                            self.pan_offset = egui::Vec2::ZERO;
                        }
                        if ui.button("Zoom 100%").clicked() {
                            ui.close_menu();
                            self.zoom_factor = Some(1.0);
                        }
                        if ui.button("Zoom In").clicked() {
                            ui.close_menu();
                            let cur = self.zoom_factor.unwrap_or(1.0);
                            self.zoom_factor = Some((cur * 1.25).clamp(0.25, 4.0));
                        }
                        if ui.button("Zoom Out").clicked() {
                            ui.close_menu();
                            let cur = self.zoom_factor.unwrap_or(1.0);
                            self.zoom_factor = Some((cur / 1.25).clamp(0.25, 4.0));
                        }
                    });

                    ui.menu_button("Tools", |ui| {
                        if ui
                            .add_enabled(
                                !self.is_hardware_busy(),
                                egui::Button::new("Refresh Devices"),
                            )
                            .clicked()
                        {
                            ui.close_menu();
                            self.refresh_devices(ctx.clone());
                        }
                    });

                    ui.menu_button("Help", |ui| {
                        if ui.button("Quick Guide & About").clicked() {
                            ui.close_menu();
                            self.active_view = RailView::Help;
                        }
                        if ui.button("Check for Updates...").clicked() {
                            ui.close_menu();
                            self.active_view = RailView::Settings;
                            self.start_update_check(ctx.clone(), false);
                        }
                    });

                    if let UpdateState::Available(ref rel) = self.update_state {
                        let tag = rel.tag_name.clone();
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new(format!("Update {tag} Available"))
                                            .size(11.5)
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(ACCENT_GREEN)
                                    .corner_radius(12.0),
                                )
                                .clicked()
                            {
                                self.active_view = RailView::Settings;
                            }
                        });
                    }
                });
            });
    }

    fn draw_left_rail(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("nav_rail")
            .resizable(false)
            .exact_width(58.0)
            .frame(
                egui::Frame::new()
                    .fill(BG_CARD)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(egui::Margin::symmetric(8, 12)),
            )
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    if let Some(logo) = &self.app_logo {
                        ui.image((logo.id(), egui::vec2(36.0, 36.0)));
                        ui.add_space(10.0);
                    }

                    // "+" New Document button above Home (clears workspace without auto-scanning)
                    let (new_rect, new_resp) =
                        ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
                    let new_fill = if new_resp.hovered() {
                        ACCENT_BLUE_TINT
                    } else {
                        egui::Color32::from_rgb(241, 245, 250)
                    };
                    ui.painter().rect_filled(new_rect, 12.0, new_fill);
                    ui.painter().rect_stroke(
                        new_rect,
                        12.0,
                        egui::Stroke::new(1.0_f32, BORDER_SUBTLE),
                        egui::StrokeKind::Inside,
                    );
                    Self::paint_plus_icon(ui.painter(), new_rect, ACCENT_BLUE);
                    if new_resp
                        .on_hover_text("New Document (Clear Pages)")
                        .clicked()
                    {
                        self.start_new_document();
                    }

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(10.0);

                    let items = [
                        (RailView::Workspace, "AnyPrint"),
                        (RailView::Presets, "ID & Layout Presets"),
                        (RailView::Recent, "Recent Scans"),
                        (RailView::Settings, "Default Settings"),
                        (RailView::Help, "Help & Tips"),
                    ];

                    for (view, tooltip) in items {
                        let active = self.active_view == view;
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
                        let fill = if active {
                            ACCENT_BLUE
                        } else if resp.hovered() {
                            ACCENT_BLUE_TINT
                        } else {
                            egui::Color32::TRANSPARENT
                        };
                        ui.painter().rect_filled(rect, 12.0, fill);

                        let fg = if active {
                            egui::Color32::WHITE
                        } else {
                            TEXT_MUTED
                        };
                        match view {
                            RailView::Workspace => Self::paint_home_icon(ui.painter(), rect, fg),
                            RailView::Presets => Self::paint_presets_icon(ui.painter(), rect, fg),
                            RailView::Recent => Self::paint_clock_icon(ui.painter(), rect, fg),
                            RailView::Settings => Self::paint_settings_icon(ui.painter(), rect, fg),
                            RailView::Help => Self::paint_info_icon(ui.painter(), rect, fg),
                        }

                        if view == RailView::Settings
                            && matches!(self.update_state, UpdateState::Available(_))
                        {
                            ui.painter().circle_filled(
                                egui::pos2(rect.right() - 7.0, rect.top() + 7.0),
                                4.5,
                                ACCENT_GREEN,
                            );
                        }

                        if resp.on_hover_text(tooltip).clicked() {
                            self.active_view = view;
                            if view == RailView::Presets {
                                self.sync_presets_from_workspace_if_empty(ctx, false);
                            }
                        }
                        ui.add_space(10.0);
                    }
                });
            });
    }

    fn draw_devices_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        Self::card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                let (badge_rect, _) =
                    ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(badge_rect.center(), 17.0, ACCENT_BLUE_TINT);
                Self::paint_printer_badge(ui.painter(), badge_rect, ACCENT_BLUE);

                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("Devices")
                            .strong()
                            .size(14.5)
                            .color(TEXT_DARK),
                    );
                    let ready = self.selected_scanner.is_some() && self.selected_printer.is_some();
                    ui.colored_label(
                        if ready { ACCENT_GREEN } else { TEXT_MUTED },
                        egui::RichText::new(if ready { "Ready" } else { "Check USB" }).size(12.0),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (ref_rect, ref_resp) =
                        ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::click());
                    let bg = if ref_resp.hovered() {
                        ACCENT_BLUE_TINT
                    } else {
                        egui::Color32::from_rgb(245, 247, 251)
                    };
                    ui.painter().circle_filled(ref_rect.center(), 15.0, bg);
                    ui.painter().circle_stroke(
                        ref_rect.center(),
                        15.0,
                        egui::Stroke::new(1.0_f32, BORDER_SUBTLE),
                    );
                    Self::paint_refresh_icon(ui.painter(), ref_rect, TEXT_DARK);
                    if ref_resp
                        .on_hover_text("Refresh Scanner & Printer")
                        .clicked()
                        && !self.is_hardware_busy()
                    {
                        self.refresh_devices(ctx.clone());
                    }
                });
            });

            ui.add_space(6.0);

            let scanner_text = self
                .selected_scanner
                .and_then(|i| self.scanners.get(i))
                .map(ScannerDevice::display_name)
                .unwrap_or_else(|| "No scanner found".to_owned());

            egui::ComboBox::from_id_salt("scanner_combo")
                .width(ui.available_width())
                .selected_text(scanner_text)
                .show_ui(ui, |ui| {
                    for (idx, scanner) in self.scanners.iter().enumerate() {
                        let selected = self.selected_scanner == Some(idx);
                        if ui
                            .selectable_label(selected, scanner.display_name())
                            .clicked()
                        {
                            self.selected_scanner = Some(idx);
                            self.settings.last_scanner_id = Some(scanner.id.clone());
                            self.settings.save();
                        }
                    }
                });

            ui.add_space(5.0);

            let printer_text = self
                .selected_printer
                .and_then(|i| self.printers.get(i))
                .map(|p| format!("{} ({})", p.name, p.status_label()))
                .unwrap_or_else(|| "No printer found".to_owned());

            egui::ComboBox::from_id_salt("printer_combo")
                .width(ui.available_width())
                .selected_text(printer_text)
                .show_ui(ui, |ui| {
                    for (idx, printer) in self.printers.iter().enumerate() {
                        let selected = self.selected_printer == Some(idx);
                        let label = format!("{} ({})", printer.name, printer.status_label());
                        if ui.selectable_label(selected, label).clicked() {
                            self.selected_printer = Some(idx);
                            self.settings.last_printer_name = Some(printer.name.clone());
                            self.settings.save();
                        }
                    }
                });
        });
    }

    fn draw_scan_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        Self::card_frame().show(ui, |ui| {
            ui.label(
                egui::RichText::new("Scan Settings")
                    .strong()
                    .size(14.5)
                    .color(TEXT_DARK),
            );
            ui.add_space(6.0);

            let label_w = 46.0;
            ui.horizontal(|ui| {
                ui.add_sized(
                    [label_w, 28.0],
                    egui::Label::new(egui::RichText::new("DPI").color(TEXT_MUTED)),
                );
                let seg_w = ((ui.available_width() - 8.0) / 3.0).max(52.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                for (dpi, label) in [
                    (ScanDpi::Dpi150, "150"),
                    (ScanDpi::Dpi300, "300"),
                    (ScanDpi::Dpi600, "600"),
                ] {
                    if Self::pill_toggle(ui, self.settings.scan_dpi == dpi, label, seg_w) {
                        self.settings.scan_dpi = dpi;
                        self.settings.save();
                    }
                }
            });

            ui.add_space(5.0);

            ui.horizontal(|ui| {
                ui.add_sized(
                    [label_w, 28.0],
                    egui::Label::new(egui::RichText::new("Mode").color(TEXT_MUTED)),
                );
                let half_w = ((ui.available_width() - 4.0) / 2.0).max(70.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                for mode in [ScanColorMode::Color, ScanColorMode::Grayscale] {
                    if Self::pill_toggle(ui, self.settings.scan_color == mode, mode.label(), half_w)
                    {
                        self.settings.scan_color = mode;
                        self.settings.save();
                    }
                }
            });

            ui.add_space(8.0);
            let can_scan = !self.is_hardware_busy() && self.selected_scanner.is_some();
            let (scan_label, target) = if self.pages.is_empty() {
                (
                    if self.scanning {
                        "Scanning..."
                    } else {
                        "Scan Page"
                    },
                    ScanTarget::ReplaceDocument,
                )
            } else {
                (
                    if self.scanning {
                        "Scanning..."
                    } else {
                        "+ Add Page (Scan Next)"
                    },
                    ScanTarget::AppendPage,
                )
            };

            if Self::pill_action_button(
                ui,
                can_scan,
                scan_label,
                PillStyle {
                    fill: ACCENT_BLUE,
                    text_color: egui::Color32::WHITE,
                    stroke: egui::Stroke::NONE,
                    height: 38.0,
                },
                Some(Self::paint_scan_icon),
            ) {
                self.start_scan(ctx.clone(), target);
            }
        });
    }

    fn draw_sliders_grid(ui: &mut egui::Ui, params: &mut EditParams) -> bool {
        let mut changed = false;
        let slider_w = (ui.available_width() - 160.0).max(105.0);
        ui.spacing_mut().slider_width = slider_w;

        let mut row_slider = |label: &str,
                              val: &mut f32,
                              range: std::ops::RangeInclusive<f32>,
                              scale: f32| {
            let mut pct = (*val * scale).round();
            ui.horizontal(|ui| {
                ui.add_sized(
                    [102.0, 20.0],
                    egui::Label::new(egui::RichText::new(label).size(12.5).color(TEXT_DARK)),
                );
                if ui
                    .add(egui::Slider::new(&mut pct, range).show_value(false))
                    .changed()
                {
                    *val = pct / scale;
                    changed = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let text = format!("{:.0}", pct);
                    ui.add_sized(
                        [36.0, 20.0],
                        egui::Label::new(egui::RichText::new(text).size(12.0).color(TEXT_MUTED)),
                    );
                });
            });
        };

        row_slider("Brightness", &mut params.brightness, -100.0..=100.0, 100.0);
        row_slider("Contrast", &mut params.contrast, -100.0..=100.0, 100.0);
        row_slider("Black Point", &mut params.black_point, 0.0..=100.0, 100.0);
        row_slider("Highlights", &mut params.highlights, 0.0..=100.0, 100.0);
        row_slider("Sharpness", &mut params.sharpness, 0.0..=200.0, 100.0);
        row_slider(
            "Colour Depth",
            &mut params.color_intensity,
            0.0..=200.0,
            100.0,
        );
        row_slider("Warmth", &mut params.warmth, -100.0..=100.0, 100.0);

        changed
    }

    fn draw_adjust_card(&mut self, ui: &mut egui::Ui) {
        Self::card_frame().show(ui, |ui| {
            ui.label(
                egui::RichText::new("Adjust Page")
                    .strong()
                    .size(14.5)
                    .color(TEXT_DARK),
            );
            ui.add_space(6.0);

            let half_w = (ui.available_width() - 4.0) / 2.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if Self::pill_toggle(ui, self.adjust_tab == AdjustTab::Auto, "Auto", half_w) {
                    self.adjust_tab = AdjustTab::Auto;
                }
                if Self::pill_toggle(ui, self.adjust_tab == AdjustTab::Manual, "Manual", half_w) {
                    self.adjust_tab = AdjustTab::Manual;
                }
            });

            ui.add_space(6.0);

            let has_image = self.active_page().is_some();
            let idx = self.current_page;
            let mut changed = false;

            match self.adjust_tab {
                AdjustTab::Auto => {
                    let preset = self.settings.document_preset;
                    let page_state = self.active_page().map(|p| {
                        let e = &p.edit_params;
                        let has_tone_or_enhance = e.enhance_document
                            || e.brightness.abs() > 0.01
                            || e.contrast.abs() > 0.01
                            || e.black_point.abs() > 0.01
                            || e.highlights.abs() > 0.01
                            || e.sharpness.abs() > 0.01
                            || (e.color_intensity - 1.0).abs() > 0.01
                            || e.warmth.abs() > 0.01;
                        let has_crop = !e.crop.is_full();
                        let has_quad = e.perspective_quad.is_some();
                        let is_bank_preset = e.enhance_document && e.rotation_steps == 1;
                        let is_normal_preset = !e.enhance_document
                            && (e.contrast - 0.12).abs() < 0.02
                            && (e.color_intensity - 1.15).abs() < 0.02
                            && e.rotation_steps == 0;
                        let any_edit =
                            has_tone_or_enhance || has_crop || has_quad || e.rotation_steps != 0;
                        (
                            has_tone_or_enhance,
                            has_crop,
                            has_quad,
                            is_bank_preset,
                            is_normal_preset,
                            any_edit,
                        )
                    });
                    let (
                        auto_active,
                        crop_active,
                        quad_active,
                        page_bank,
                        page_normal,
                        has_any_edit,
                    ) = page_state.unwrap_or((false, false, false, false, false, false));

                    let half_card_w = (ui.available_width() - 6.0) * 0.5;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;

                        // Bank Passbook card
                        let bank_active = if has_image {
                            page_bank
                        } else {
                            preset == DocumentPreset::BankPassbook
                        };
                        let bank_frame = egui::Frame::new()
                            .fill(if bank_active {
                                ACCENT_BLUE_TINT
                            } else {
                                egui::Color32::from_rgb(248, 250, 253)
                            })
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                if bank_active {
                                    ACCENT_BLUE
                                } else {
                                    BORDER_SUBTLE
                                },
                            ))
                            .corner_radius(10.0)
                            .inner_margin(8.0);

                        let bank_resp = bank_frame.show(ui, |ui| {
                            ui.style_mut().interaction.selectable_labels = false;
                            ui.set_width(half_card_w - 18.0);
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("Bank Passbook")
                                            .strong()
                                            .size(12.5)
                                            .color(if bank_active {
                                                ACCENT_BLUE
                                            } else {
                                                TEXT_DARK
                                            }),
                                    );
                                    if bank_active {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.colored_label(
                                                    ACCENT_BLUE,
                                                    egui::RichText::new("On").size(11.0).strong(),
                                                );
                                            },
                                        );
                                    }
                                });
                                ui.label(
                                    egui::RichText::new("Strong ink boost & 90 deg")
                                        .size(10.5)
                                        .color(TEXT_MUTED),
                                );
                            });
                        });

                        if bank_resp
                            .response
                            .interact(egui::Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            let next = if bank_active {
                                DocumentPreset::None
                            } else {
                                DocumentPreset::BankPassbook
                            };
                            self.settings.document_preset = next;
                            self.settings.save();
                            self.apply_preset_to_current(next);
                        }

                        // Normal Doc card
                        let normal_active = if has_image {
                            page_normal
                        } else {
                            preset == DocumentPreset::NormalDoc
                        };
                        let normal_frame = egui::Frame::new()
                            .fill(if normal_active {
                                ACCENT_BLUE_TINT
                            } else {
                                egui::Color32::from_rgb(248, 250, 253)
                            })
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                if normal_active {
                                    ACCENT_BLUE
                                } else {
                                    BORDER_SUBTLE
                                },
                            ))
                            .corner_radius(10.0)
                            .inner_margin(8.0);

                        let normal_resp = normal_frame.show(ui, |ui| {
                            ui.style_mut().interaction.selectable_labels = false;
                            ui.set_width(half_card_w - 18.0);
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("Normal Doc")
                                            .strong()
                                            .size(12.5)
                                            .color(if normal_active {
                                                ACCENT_BLUE
                                            } else {
                                                TEXT_DARK
                                            }),
                                    );
                                    if normal_active {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.colored_label(
                                                    ACCENT_BLUE,
                                                    egui::RichText::new("On").size(11.0).strong(),
                                                );
                                            },
                                        );
                                    }
                                });
                                ui.label(
                                    egui::RichText::new("Gentle detail & natural tone")
                                        .size(10.5)
                                        .color(TEXT_MUTED),
                                );
                            });
                        });

                        if normal_resp
                            .response
                            .interact(egui::Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            let next = if normal_active {
                                DocumentPreset::None
                            } else {
                                DocumentPreset::NormalDoc
                            };
                            self.settings.document_preset = next;
                            self.settings.save();
                            self.apply_preset_to_current(next);
                        }
                    });

                    if self.settings.scan_color != ScanColorMode::Color
                        || self.settings.scan_dpi != ScanDpi::Dpi300
                    {
                        ui.add_space(5.0);
                        if Self::pill_action_button(
                            ui,
                            true,
                            "Use Colour + 300 DPI (Best for Stamps)",
                            PillStyle {
                                fill: ACCENT_BLUE_TINT,
                                text_color: ACCENT_BLUE,
                                stroke: egui::Stroke::new(
                                    1.0_f32,
                                    ACCENT_BLUE.gamma_multiply(0.35),
                                ),
                                height: 26.0,
                            },
                            None,
                        ) {
                            self.settings.scan_color = ScanColorMode::Color;
                            self.settings.scan_dpi = ScanDpi::Dpi300;
                            self.settings.save();
                        }
                    }

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let btn_w = (ui.available_width() - 6.0) / 2.0;

                        let auto_label = if auto_active {
                            "Auto Adjust (On)"
                        } else {
                            "Auto Adjust"
                        };
                        let apply_btn = egui::Button::new(
                            egui::RichText::new(auto_label)
                                .color(if auto_active {
                                    egui::Color32::WHITE
                                } else {
                                    TEXT_DARK
                                })
                                .strong(),
                        )
                        .fill(if auto_active {
                            ACCENT_BLUE
                        } else {
                            egui::Color32::from_rgb(244, 247, 252)
                        })
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            if auto_active {
                                ACCENT_BLUE
                            } else {
                                BORDER_SUBTLE
                            },
                        ))
                        .corner_radius(16.0)
                        .min_size(egui::vec2(btn_w, 30.0));
                        if ui.add_enabled(has_image, apply_btn).clicked() {
                            if auto_active {
                                if let Some(page) = self.pages.get_mut(idx) {
                                    let saved_crop = page.edit_params.crop;
                                    let saved_quad = page.edit_params.perspective_quad;
                                    page.edit_params = EditParams {
                                        crop: saved_crop,
                                        perspective_quad: saved_quad,
                                        ..Default::default()
                                    };
                                    changed = true;
                                }
                            } else {
                                self.apply_auto_adjust();
                            }
                        }

                        let crop_label = if crop_active {
                            "Auto Crop (On)"
                        } else {
                            "Auto Crop"
                        };
                        let crop_btn = egui::Button::new(
                            egui::RichText::new(crop_label)
                                .color(if crop_active { ACCENT_BLUE } else { TEXT_DARK })
                                .strong(),
                        )
                        .fill(if crop_active {
                            ACCENT_BLUE_TINT
                        } else {
                            egui::Color32::from_rgb(244, 247, 252)
                        })
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            if crop_active {
                                ACCENT_BLUE
                            } else {
                                BORDER_SUBTLE
                            },
                        ))
                        .corner_radius(16.0)
                        .min_size(egui::vec2(btn_w, 30.0));
                        if ui.add_enabled(has_image, crop_btn).clicked() {
                            if let Some(page) = self.pages.get_mut(idx) {
                                if crop_active {
                                    page.edit_params.crop = CropRect::default();
                                    self.status_message = "Cleared crop.".to_owned();
                                } else {
                                    page.edit_params.perspective_quad = None;
                                    let detected = auto_crop_document(
                                        &page.original_image,
                                        page.edit_params.rotation_steps,
                                    );
                                    self.status_message = if detected.is_full() {
                                        "Document already fills the page cleanly.".to_owned()
                                    } else {
                                        "Applied auto-crop to detected document bounds.".to_owned()
                                    };
                                    page.edit_params.crop = detected;
                                }
                                self.crop_mode = false;
                                self.quad_crop_mode = false;
                                self.quad_drag_corner = None;
                                changed = true;
                            }
                        }
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let half_w = (ui.available_width() - 6.0) / 2.0;

                        if self.quad_crop_mode {
                            let apply_quad_btn = egui::Button::new(
                                egui::RichText::new("Apply Crop")
                                    .color(egui::Color32::WHITE)
                                    .strong(),
                            )
                            .fill(ACCENT_GREEN)
                            .corner_radius(16.0)
                            .min_size(egui::vec2(half_w, 28.0));
                            if ui.add_enabled(has_image, apply_quad_btn).clicked() {
                                self.apply_quad_crop();
                            }
                            let cancel_quad_btn = egui::Button::new("Cancel")
                                .fill(BG_CARD)
                                .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                .corner_radius(16.0)
                                .min_size(egui::vec2(half_w, 28.0));
                            if ui.add(cancel_quad_btn).clicked() {
                                self.cancel_quad_crop();
                            }
                        } else {
                            let quad_label = if quad_active {
                                "4-Corner (On)"
                            } else {
                                "4-Corner Crop"
                            };
                            let quad_btn = egui::Button::new(
                                egui::RichText::new(quad_label).color(if quad_active {
                                    ACCENT_BLUE
                                } else {
                                    TEXT_DARK
                                }),
                            )
                            .fill(if quad_active {
                                ACCENT_BLUE_TINT
                            } else {
                                egui::Color32::from_rgb(244, 247, 252)
                            })
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                if quad_active {
                                    ACCENT_BLUE
                                } else {
                                    BORDER_SUBTLE
                                },
                            ))
                            .corner_radius(16.0)
                            .min_size(egui::vec2(half_w, 28.0));
                            if ui.add_enabled(has_image, quad_btn).clicked() {
                                self.enter_quad_crop_mode();
                            }

                            if ui
                                .add_enabled(
                                    has_image && has_any_edit,
                                    egui::Button::new("Reset to Original")
                                        .fill(BG_CARD)
                                        .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .corner_radius(16.0)
                                        .min_size(egui::vec2(half_w, 28.0)),
                                )
                                .clicked()
                            {
                                if let Some(page) = self.pages.get_mut(idx) {
                                    page.edit_params = EditParams::default();
                                    self.zoom_factor = None;
                                    self.pan_offset = egui::Vec2::ZERO;
                                    self.crop_mode = false;
                                    self.quad_crop_mode = false;
                                    self.quad_drag_corner = None;
                                    self.status_message = "Reset page to original scan.".to_owned();
                                    changed = true;
                                }
                            }
                        }
                    });
                }
                AdjustTab::Manual => {
                    let mut enter_quad_crop = false;
                    let mut do_apply_quad = false;
                    let mut do_cancel_quad = false;
                    if let Some(page) = self.pages.get_mut(idx) {
                        ui.add_enabled_ui(true, |ui| {
                            let enhance_btn = egui::Button::new(
                                egui::RichText::new(if page.edit_params.enhance_document {
                                    "Enhance Document (On)"
                                } else {
                                    "Enhance Document"
                                })
                                .strong()
                                .color(
                                    if page.edit_params.enhance_document {
                                        egui::Color32::WHITE
                                    } else {
                                        ACCENT_GREEN
                                    },
                                ),
                            )
                            .fill(if page.edit_params.enhance_document {
                                ACCENT_GREEN
                            } else {
                                egui::Color32::from_rgb(232, 245, 236)
                            })
                            .corner_radius(16.0)
                            .min_size(egui::vec2(ui.available_width(), 30.0));

                            if ui.add(enhance_btn).clicked() {
                                page.edit_params.enhance_document =
                                    !page.edit_params.enhance_document;
                                changed = true;
                            }

                            ui.add_space(5.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Rotate L").clicked() {
                                    page.edit_params.rotate_ccw();
                                    changed = true;
                                }
                                if ui.button("Rotate R").clicked() {
                                    page.edit_params.rotate_cw();
                                    changed = true;
                                }
                                let crop_btn = egui::Button::new(if self.crop_mode {
                                    "Cancel Crop"
                                } else {
                                    "Crop"
                                })
                                .selected(self.crop_mode);
                                if ui.add(crop_btn).clicked() {
                                    self.crop_mode = !self.crop_mode;
                                    self.crop_drag_start = None;
                                    self.crop_drag_current = None;
                                    self.quad_crop_mode = false;
                                    self.quad_drag_corner = None;
                                }
                                if self.quad_crop_mode {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new("Apply Crop")
                                                    .color(egui::Color32::WHITE)
                                                    .strong(),
                                            )
                                            .fill(ACCENT_GREEN),
                                        )
                                        .clicked()
                                    {
                                        do_apply_quad = true;
                                    }
                                    if ui.button("Cancel 4-Corner").clicked() {
                                        do_cancel_quad = true;
                                    }
                                } else {
                                    let quad_btn = egui::Button::new("4-Corner")
                                        .selected(page.edit_params.perspective_quad.is_some());
                                    if ui.add(quad_btn).clicked() {
                                        enter_quad_crop = true;
                                    }
                                }
                                if ui.button("Reset").clicked() {
                                    page.edit_params = EditParams::default();
                                    self.zoom_factor = None;
                                    self.pan_offset = egui::Vec2::ZERO;
                                    self.crop_mode = false;
                                    self.quad_crop_mode = false;
                                    self.quad_drag_corner = None;
                                    changed = true;
                                }
                            });

                            if (!page.edit_params.crop.is_full()
                                || page.edit_params.perspective_quad.is_some())
                                && ui.button("Clear Crop").clicked()
                            {
                                page.edit_params.crop = CropRect::default();
                                page.edit_params.perspective_quad = None;
                                changed = true;
                            }

                            ui.add_space(5.0);
                            if Self::draw_sliders_grid(ui, &mut page.edit_params) {
                                changed = true;
                            }
                        });
                    } else {
                        ui.label(
                            egui::RichText::new("Scan a page first to adjust sliders.")
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                    }
                    if do_apply_quad {
                        self.apply_quad_crop();
                    } else if do_cancel_quad {
                        self.cancel_quad_crop();
                    } else if enter_quad_crop {
                        self.enter_quad_crop_mode();
                    }
                }
            }

            if changed {
                self.queue_preview_update(idx);
            }
        });
    }

    fn draw_print_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let has_image = !self.pages.is_empty();
        let can_print = has_image && !self.is_hardware_busy() && self.selected_printer.is_some();

        Self::card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Print")
                        .strong()
                        .size(14.5)
                        .color(TEXT_DARK),
                );
                if self.pages.len() > 1 {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!("{} pages ready", self.pages.len()))
                                .size(12.0)
                                .color(ACCENT_BLUE),
                        );
                    });
                }
            });
            ui.add_space(6.0);

            let print_label = if self.printing {
                "Printing..."
            } else if self.pages.len() > 1 {
                "Print Pages..."
            } else {
                "Print"
            };
            if Self::pill_action_button(
                ui,
                can_print,
                print_label,
                PillStyle {
                    fill: ACCENT_GREEN,
                    text_color: egui::Color32::WHITE,
                    stroke: egui::Stroke::NONE,
                    height: 38.0,
                },
                Some(Self::paint_printer_badge),
            ) {
                self.open_print_dialog();
            }

            ui.add_space(6.0);
            let save_label = if self.saving {
                "Saving..."
            } else if self.pages.len() > 1 {
                "Save All as PDF / PNG"
            } else {
                "Save as PDF / PNG"
            };
            if Self::pill_action_button(
                ui,
                has_image && !self.is_hardware_busy(),
                save_label,
                PillStyle {
                    fill: BG_CARD,
                    text_color: TEXT_DARK,
                    stroke: egui::Stroke::new(1.0_f32, BORDER_SUBTLE),
                    height: 32.0,
                },
                Some(Self::paint_download_icon),
            ) {
                self.start_save(ctx.clone());
            }
        });
    }

    fn draw_popups(&mut self, ctx: &egui::Context) {
        // 1. Live Scan Progress Modal Popup
        if self.scanning {
            egui::Area::new(egui::Id::new("scan_modal_backdrop"))
                .fixed_pos(egui::pos2(0.0, 0.0))
                .order(egui::Order::Middle)
                .show(ctx, |ui| {
                    let screen = ctx.screen_rect();
                    ui.painter().rect_filled(
                        screen,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(15, 23, 42, 65),
                    );
                    ui.allocate_rect(screen, egui::Sense::click());
                });

            let scanner_name = self
                .selected_scanner
                .and_then(|i| self.scanners.get(i))
                .map(ScannerDevice::display_name)
                .unwrap_or_else(|| "Canon Scanner".to_owned());

            egui::Window::new("Scanning Page")
                .collapsible(false)
                .resizable(false)
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(BG_CARD)
                        .corner_radius(16.0)
                        .inner_margin(20.0),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(340.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new(format!("Scanning from {scanner_name}"))
                                    .strong()
                                    .size(14.5)
                                    .color(TEXT_DARK),
                            );
                            ui.label(
                                egui::RichText::new(&self.scan_stage_text)
                                    .size(12.5)
                                    .color(TEXT_MUTED),
                            );
                        });
                    });

                    ui.add_space(12.0);
                    ui.add(
                        egui::ProgressBar::new(self.scan_progress)
                            .desired_width(ui.available_width())
                            .show_percentage()
                            .animate(true),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("Keep the scanner lid closed until the page finishes.")
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                });
            return;
        }

        // 1b. Live PDF / Image Import Progress Modal Popup
        if self.importing {
            egui::Area::new(egui::Id::new("import_modal_backdrop"))
                .fixed_pos(egui::pos2(0.0, 0.0))
                .order(egui::Order::Middle)
                .show(ctx, |ui| {
                    let screen = ctx.screen_rect();
                    ui.painter().rect_filled(
                        screen,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(15, 23, 42, 65),
                    );
                    ui.allocate_rect(screen, egui::Sense::click());
                });

            egui::Window::new("Opening File")
                .collapsible(false)
                .resizable(false)
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(BG_CARD)
                        .corner_radius(16.0)
                        .inner_margin(20.0),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(340.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("Importing PDF / Image")
                                    .strong()
                                    .size(14.5)
                                    .color(TEXT_DARK),
                            );
                            ui.label(
                                egui::RichText::new(&self.import_stage_text)
                                    .size(12.5)
                                    .color(TEXT_MUTED),
                            );
                        });
                    });

                    ui.add_space(12.0);
                    ui.add(
                        egui::ProgressBar::new(self.import_progress)
                            .desired_width(ui.available_width())
                            .show_percentage()
                            .animate(true),
                    );
                });
            return;
        }

        // 1c. Dropped file prompt when pages already exist
        if let Some(paths) = self.pending_drop_paths.clone() {
            egui::Area::new(egui::Id::new("drop_choice_backdrop"))
                .fixed_pos(egui::pos2(0.0, 0.0))
                .order(egui::Order::Middle)
                .show(ctx, |ui| {
                    let screen = ctx.screen_rect();
                    ui.painter().rect_filled(
                        screen,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(15, 23, 42, 55),
                    );
                    ui.allocate_rect(screen, egui::Sense::click());
                });

            let mut choice: Option<ScanTarget> = None;
            let mut cancel = false;

            egui::Window::new("Open Dropped File")
                .collapsible(false)
                .resizable(false)
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(BG_CARD)
                        .corner_radius(16.0)
                        .inner_margin(18.0),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(340.0);
                    let file_label = paths
                        .first()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("file");
                    ui.label(
                        egui::RichText::new(format!("Open \"{file_label}\"?"))
                            .strong()
                            .size(14.5)
                            .color(TEXT_DARK),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(
                            "Replace your current document or add these pages at the end?",
                        )
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let btn_w = (ui.available_width() - 12.0) / 3.0;
                        if ui
                            .add(
                                egui::Button::new("Cancel")
                                    .corner_radius(16.0)
                                    .min_size(egui::vec2(btn_w, 34.0)),
                            )
                            .clicked()
                        {
                            cancel = true;
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Replace").color(TEXT_DARK).strong(),
                                )
                                .fill(ACCENT_BLUE_TINT)
                                .corner_radius(16.0)
                                .min_size(egui::vec2(btn_w, 34.0)),
                            )
                            .clicked()
                        {
                            choice = Some(ScanTarget::ReplaceDocument);
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("+ Append")
                                        .color(egui::Color32::WHITE)
                                        .strong(),
                                )
                                .fill(ACCENT_BLUE)
                                .corner_radius(16.0)
                                .min_size(egui::vec2(btn_w, 34.0)),
                            )
                            .clicked()
                        {
                            choice = Some(ScanTarget::AppendPage);
                        }
                    });
                });

            if cancel {
                self.pending_drop_paths = None;
            } else if let Some(target) = choice {
                self.pending_drop_paths = None;
                self.start_import(ctx.clone(), paths, target);
            }
            return;
        }

        // 1b. Live PDF / Image Import Progress Modal Popup
        if self.importing {
            egui::Area::new(egui::Id::new("import_modal_backdrop"))
                .fixed_pos(egui::pos2(0.0, 0.0))
                .order(egui::Order::Middle)
                .show(ctx, |ui| {
                    let screen = ctx.screen_rect();
                    ui.painter().rect_filled(
                        screen,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(15, 23, 42, 65),
                    );
                    ui.allocate_rect(screen, egui::Sense::click());
                });

            egui::Window::new("Opening File")
                .collapsible(false)
                .resizable(false)
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(BG_CARD)
                        .corner_radius(16.0)
                        .inner_margin(20.0),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(340.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("Importing PDF / Image")
                                    .strong()
                                    .size(14.5)
                                    .color(TEXT_DARK),
                            );
                            ui.label(
                                egui::RichText::new(&self.import_stage_text)
                                    .size(12.5)
                                    .color(TEXT_MUTED),
                            );
                        });
                    });

                    ui.add_space(12.0);
                    ui.add(
                        egui::ProgressBar::new(self.import_progress)
                            .desired_width(ui.available_width())
                            .show_percentage()
                            .animate(true),
                    );
                });
            return;
        }

        // 1c. Dropped file prompt when pages already exist
        if let Some(paths) = self.pending_drop_paths.clone() {
            egui::Area::new(egui::Id::new("drop_choice_backdrop"))
                .fixed_pos(egui::pos2(0.0, 0.0))
                .order(egui::Order::Middle)
                .show(ctx, |ui| {
                    let screen = ctx.screen_rect();
                    ui.painter().rect_filled(
                        screen,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(15, 23, 42, 55),
                    );
                    ui.allocate_rect(screen, egui::Sense::click());
                });

            let mut choice: Option<ScanTarget> = None;
            let mut cancel = false;

            egui::Window::new("Open Dropped File")
                .collapsible(false)
                .resizable(false)
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(BG_CARD)
                        .corner_radius(16.0)
                        .inner_margin(18.0),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(340.0);
                    let file_label = paths
                        .first()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("file");
                    ui.label(
                        egui::RichText::new(format!("Open \"{file_label}\"?"))
                            .strong()
                            .size(14.5)
                            .color(TEXT_DARK),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(
                            "Replace your current document or add these pages at the end?",
                        )
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let btn_w = (ui.available_width() - 12.0) / 3.0;
                        if ui
                            .add(
                                egui::Button::new("Cancel")
                                    .corner_radius(16.0)
                                    .min_size(egui::vec2(btn_w, 34.0)),
                            )
                            .clicked()
                        {
                            cancel = true;
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Replace").color(TEXT_DARK).strong(),
                                )
                                .fill(ACCENT_BLUE_TINT)
                                .corner_radius(16.0)
                                .min_size(egui::vec2(btn_w, 34.0)),
                            )
                            .clicked()
                        {
                            choice = Some(ScanTarget::ReplaceDocument);
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("+ Append")
                                        .color(egui::Color32::WHITE)
                                        .strong(),
                                )
                                .fill(ACCENT_BLUE)
                                .corner_radius(16.0)
                                .min_size(egui::vec2(btn_w, 34.0)),
                            )
                            .clicked()
                        {
                            choice = Some(ScanTarget::AppendPage);
                        }
                    });
                });

            if cancel {
                self.pending_drop_paths = None;
            } else if let Some(target) = choice {
                self.pending_drop_paths = None;
                self.start_import(ctx.clone(), paths, target);
            }
            return;
        }

        // 2. Print Page Modal Popup
        if !self.show_print_dialog {
            return;
        }

        egui::Area::new(egui::Id::new("print_modal_backdrop"))
            .fixed_pos(egui::pos2(0.0, 0.0))
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                let screen = ctx.screen_rect();
                ui.painter().rect_filled(
                    screen,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(15, 23, 42, 55),
                );
                ui.allocate_rect(screen, egui::Sense::click());
            });

        let mut open = self.show_print_dialog;
        let mut trigger_print = false;
        let mut close_dialog = false;

        egui::Window::new("Print Page")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(BG_CARD)
                    .corner_radius(16.0)
                    .inner_margin(18.0),
            )
            .show(ctx, |ui| {
                ui.set_min_width(340.0);
                ui.add_space(2.0);

                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Copies").strong().color(TEXT_DARK));
                    ui.add_space(10.0);
                    if ui
                        .add(
                            egui::Button::new("-")
                                .corner_radius(14.0)
                                .min_size(egui::vec2(28.0, 28.0)),
                        )
                        .clicked()
                        && self.settings.print_copies > 1
                    {
                        self.settings.print_copies -= 1;
                        self.settings.save();
                    }
                    if ui
                        .add(
                            egui::DragValue::new(&mut self.settings.print_copies)
                                .range(1..=99)
                                .speed(0.2),
                        )
                        .changed()
                    {
                        self.settings.print_copies = self.settings.print_copies.clamp(1, 99);
                        self.settings.save();
                    }
                    if ui
                        .add(
                            egui::Button::new("+")
                                .corner_radius(14.0)
                                .min_size(egui::vec2(28.0, 28.0)),
                        )
                        .clicked()
                        && self.settings.print_copies < 99
                    {
                        self.settings.print_copies += 1;
                        self.settings.save();
                    }
                    ui.label(egui::RichText::new("(1 - 99)").color(TEXT_MUTED));
                });

                if self.pages.len() > 1 {
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("Pages").strong().color(TEXT_DARK));
                    ui.add_space(4.0);
                    let half_w = (ui.available_width() - 8.0) * 0.5;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if Self::pill_toggle(
                            ui,
                            self.print_scope == PrintScope::AllPages,
                            &format!("All Pages ({})", self.pages.len()),
                            half_w,
                        ) {
                            self.print_scope = PrintScope::AllPages;
                        }
                        if Self::pill_toggle(
                            ui,
                            self.print_scope == PrintScope::CurrentPage,
                            &format!("Page {} Only", self.current_page + 1),
                            half_w,
                        ) {
                            self.print_scope = PrintScope::CurrentPage;
                        }
                    });
                }

                ui.add_space(12.0);
                ui.label(egui::RichText::new("Colour Type").strong().color(TEXT_DARK));
                ui.add_space(6.0);

                let half_w = (ui.available_width() - 8.0) * 0.5;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if Self::pill_toggle(
                        ui,
                        self.settings.print_color == PrintColorMode::BlackAndWhite,
                        "Grayscale (B&W)",
                        half_w,
                    ) {
                        self.settings.print_color = PrintColorMode::BlackAndWhite;
                        self.settings.save();
                    }
                    if Self::pill_toggle(
                        ui,
                        self.settings.print_color == PrintColorMode::Color,
                        "Colour",
                        half_w,
                    ) {
                        self.settings.print_color = PrintColorMode::Color;
                        self.settings.save();
                    }
                });

                ui.add_space(12.0);

                let more_label = if self.show_print_more_options {
                    "v More Options"
                } else {
                    "> More Options"
                };
                if ui
                    .add(
                        egui::Button::new(more_label)
                            .fill(egui::Color32::from_rgb(241, 245, 249))
                            .corner_radius(14.0)
                            .min_size(egui::vec2(ui.available_width(), 32.0)),
                    )
                    .clicked()
                {
                    self.show_print_more_options = !self.show_print_more_options;
                }

                if self.show_print_more_options {
                    ui.add_space(8.0);
                    egui::Frame::new()
                        .fill(BG_CANVAS)
                        .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .corner_radius(10.0)
                        .inner_margin(10.0)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Paper:");
                                for paper in [PaperSize::A4, PaperSize::Letter] {
                                    if ui
                                        .radio_value(
                                            &mut self.settings.paper_size,
                                            paper,
                                            paper.label(),
                                        )
                                        .changed()
                                    {
                                        self.settings.save();
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label("Quality:");
                                for q in [
                                    PrintQuality::Draft,
                                    PrintQuality::Normal,
                                    PrintQuality::High,
                                ] {
                                    if ui
                                        .radio_value(&mut self.settings.print_quality, q, q.label())
                                        .changed()
                                    {
                                        self.settings.save();
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label("Size:");
                                for s in [PrintScaling::FitToPage, PrintScaling::ActualSize] {
                                    if ui
                                        .radio_value(&mut self.settings.print_scaling, s, s.label())
                                        .changed()
                                    {
                                        self.settings.save();
                                    }
                                }
                            });
                        });
                }

                ui.add_space(14.0);

                ui.horizontal(|ui| {
                    let btn_w = (ui.available_width() - 8.0) * 0.5;
                    if ui
                        .add(
                            egui::Button::new(egui::RichText::new("Cancel").strong())
                                .fill(egui::Color32::from_rgb(230, 234, 242))
                                .corner_radius(18.0)
                                .min_size(egui::vec2(btn_w, 38.0)),
                        )
                        .clicked()
                    {
                        close_dialog = true;
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Print Now")
                                    .size(15.0)
                                    .strong()
                                    .color(egui::Color32::WHITE),
                            )
                            .fill(ACCENT_BLUE)
                            .corner_radius(18.0)
                            .min_size(egui::vec2(btn_w, 38.0)),
                        )
                        .clicked()
                    {
                        trigger_print = true;
                        close_dialog = true;
                    }
                });
            });

        if !open || close_dialog {
            self.show_print_dialog = false;
        }
        if trigger_print {
            self.start_print(ctx.clone());
        }
    }

    fn draw_preview_panel(&mut self, ctx: &egui::Context) {
        let holding_compare: bool = ctx
            .data(|d| d.get_temp(egui::Id::new("holding_compare")))
            .unwrap_or(false);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG_CANVAS)
                    .inner_margin(egui::Margin::symmetric(12, 6)),
            )
            .show(ctx, |ui| {
                // Floating top pill toolbar (compact centered width)
                ui.add_space(6.0);
                let top_pill_w = 290.0_f32.min(ui.available_width() - 24.0);
                let top_side_pad = ((ui.available_width() - top_pill_w) * 0.5).max(0.0);
                ui.horizontal(|ui| {
                    ui.add_space(top_side_pad);
                    egui::Frame::new()
                        .fill(BG_CARD)
                        .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .corner_radius(18.0)
                        .inner_margin(egui::Margin::symmetric(14, 4))
                        .show(ui, |ui| {
                            ui.set_height(24.0);
                            ui.horizontal(|ui| {
                                if ui.add(egui::Button::new("Fit").frame(false)).clicked() {
                                    self.zoom_factor = None;
                                    self.pan_offset = egui::Vec2::ZERO;
                                }
                                ui.separator();
                                if ui.add(egui::Button::new("-").frame(false)).clicked() {
                                    let cur = self.zoom_factor.unwrap_or(1.0);
                                    self.zoom_factor = Some((cur / 1.25).clamp(0.25, 4.0));
                                }
                                let zoom_pct = match self.zoom_factor {
                                    None => "100%".to_owned(),
                                    Some(z) => format!("{}%", (z * 100.0).round() as i32),
                                };
                                if ui
                                    .add(egui::Button::new(zoom_pct).frame(false))
                                    .on_hover_text("Reset to 100%")
                                    .clicked()
                                {
                                    self.zoom_factor = Some(1.0);
                                }
                                if ui.add(egui::Button::new("+").frame(false)).clicked() {
                                    let cur = self.zoom_factor.unwrap_or(1.0);
                                    self.zoom_factor = Some((cur * 1.25).clamp(0.25, 4.0));
                                }
                                ui.separator();
                                let compare_btn = ui.add(egui::Button::new("Compare").frame(false));
                                ui.data_mut(|d| {
                                    d.insert_temp(
                                        egui::Id::new("holding_compare"),
                                        compare_btn.is_pointer_button_down_on(),
                                    );
                                });
                            });
                        });
                });

                if holding_compare {
                    ui.vertical_centered(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(180, 90, 0),
                            "Showing Original Scan",
                        );
                    });
                } else if self.crop_mode {
                    ui.vertical_centered(|ui| {
                        ui.colored_label(ACCENT_BLUE, "Drag on the page to crop");
                    });
                } else if self.quad_crop_mode {
                    ui.add_space(4.0);
                    let bar_w = 396.0_f32.min(ui.available_width() - 24.0);
                    let side_pad = ((ui.available_width() - bar_w) * 0.5).max(0.0);
                    ui.horizontal(|ui| {
                        ui.add_space(side_pad);
                        egui::Frame::new()
                            .fill(BG_CARD)
                            .stroke(egui::Stroke::new(1.0_f32, ACCENT_BLUE.gamma_multiply(0.4)))
                            .corner_radius(16.0)
                            .inner_margin(egui::Margin::symmetric(12, 4))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("Drag 4 corners to page edges")
                                            .size(12.5)
                                            .strong()
                                            .color(TEXT_DARK),
                                    );
                                    ui.add_space(6.0);
                                    let apply_btn = egui::Button::new(
                                        egui::RichText::new("Apply Crop")
                                            .size(12.0)
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(ACCENT_GREEN)
                                    .corner_radius(14.0)
                                    .min_size(egui::vec2(92.0, 26.0));
                                    if ui.add(apply_btn).clicked() {
                                        self.apply_quad_crop();
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new("Cancel").size(12.0),
                                            )
                                            .fill(BG_CANVAS)
                                            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .corner_radius(14.0)
                                            .min_size(egui::vec2(66.0, 26.0)),
                                        )
                                        .clicked()
                                    {
                                        self.cancel_quad_crop();
                                    }
                                });
                            });
                    });
                }

                let active_tex_id = self.active_page().and_then(|page| {
                    if holding_compare {
                        page.compare_texture
                            .as_ref()
                            .or(page.preview_texture.as_ref())
                    } else {
                        page.preview_texture.as_ref()
                    }
                    .map(|t| (t.id(), t.size_vec2()))
                });

                let full_avail = ui.available_rect_before_wrap();
                let canvas_rect = egui::Rect::from_min_max(
                    full_avail.min,
                    egui::pos2(
                        full_avail.max.x,
                        (full_avail.max.y - 44.0).max(full_avail.min.y + 40.0),
                    ),
                );

                if let Some((tex_id, tex_size)) = active_tex_id {
                    let side_pad = if self.pages.len() > 1 { 116.0 } else { 36.0 };
                    let fit_scale = ((canvas_rect.width() - side_pad) / tex_size.x)
                        .min((canvas_rect.height() - 28.0) / tex_size.y)
                        .max(0.05);
                    let scale = match self.zoom_factor {
                        None => fit_scale,
                        Some(z) => fit_scale * z,
                    };
                    let display_size = tex_size * scale;

                    let center = canvas_rect.center() + self.pan_offset;
                    let img_rect = egui::Rect::from_center_size(center, display_size);

                    let shadow_rect = img_rect.expand(7.0).translate(egui::vec2(0.0, 4.0));
                    ui.painter().rect_filled(
                        shadow_rect,
                        6.0,
                        egui::Color32::from_rgba_unmultiplied(15, 23, 42, 20),
                    );
                    ui.painter()
                        .rect_filled(img_rect.expand(4.0), 3.0, egui::Color32::WHITE);
                    ui.painter().rect_stroke(
                        img_rect.expand(4.0),
                        3.0,
                        egui::Stroke::new(1.0_f32, BORDER_SUBTLE),
                        egui::StrokeKind::Outside,
                    );

                    ui.painter().image(
                        tex_id,
                        img_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );

                    let resp = ui.allocate_rect(canvas_rect, egui::Sense::drag());
                    if self.crop_mode {
                        if resp.drag_started() {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                let clamped = img_rect.clamp(pos);
                                self.crop_drag_start = Some(clamped);
                                self.crop_drag_current = Some(clamped);
                            }
                        } else if resp.dragged() {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                self.crop_drag_current = Some(img_rect.clamp(pos));
                            }
                        } else if resp.drag_stopped() {
                            if let (Some(start), Some(end)) =
                                (self.crop_drag_start.take(), self.crop_drag_current.take())
                            {
                                let sel = egui::Rect::from_two_pos(start, end);
                                if sel.width() > 12.0 && sel.height() > 12.0 {
                                    let norm_l = (sel.left() - img_rect.left()) / img_rect.width();
                                    let norm_t = (sel.top() - img_rect.top()) / img_rect.height();
                                    let norm_r = (sel.right() - img_rect.left()) / img_rect.width();
                                    let norm_b =
                                        (sel.bottom() - img_rect.top()) / img_rect.height();

                                    let idx = self.current_page;
                                    if let Some(page) = self.pages.get_mut(idx) {
                                        let cur = page.edit_params.crop;
                                        let cw = cur.right - cur.left;
                                        let ch = cur.bottom - cur.top;
                                        page.edit_params.crop = CropRect {
                                            left: cur.left + norm_l * cw,
                                            top: cur.top + norm_t * ch,
                                            right: cur.left + norm_r * cw,
                                            bottom: cur.top + norm_b * ch,
                                        }
                                        .sanitized();
                                        self.crop_mode = false;
                                        self.queue_preview_update(idx);
                                    }
                                }
                            }
                        }

                        if let (Some(start), Some(end)) =
                            (self.crop_drag_start, self.crop_drag_current)
                        {
                            let sel = egui::Rect::from_two_pos(start, end);
                            ui.painter().rect_filled(
                                sel,
                                0.0,
                                egui::Color32::from_rgba_unmultiplied(22, 114, 230, 45),
                            );
                            ui.painter().rect_stroke(
                                sel,
                                0.0,
                                egui::Stroke::new(2.0_f32, ACCENT_BLUE),
                                egui::StrokeKind::Inside,
                            );
                        }
                    } else if self.quad_crop_mode {
                        let corners = self.editing_quad.corners();
                        let to_screen = |pt: Point2| {
                            egui::pos2(
                                img_rect.left() + pt.x * img_rect.width(),
                                img_rect.top() + pt.y * img_rect.height(),
                            )
                        };
                        let mut pts = [
                            to_screen(corners[0]),
                            to_screen(corners[1]),
                            to_screen(corners[2]),
                            to_screen(corners[3]),
                        ];

                        if resp.drag_started() {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                let mut best: Option<(usize, f32)> = None;
                                for (i, p) in pts.iter().enumerate() {
                                    let dist = p.distance(pos);
                                    if dist <= 32.0
                                        && best.is_none_or(|(_, best_d)| dist < best_d)
                                    {
                                        best = Some((i, dist));
                                    }
                                }
                                self.quad_drag_corner = best.map(|(i, _)| i);
                            }
                        } else if resp.dragged() {
                            if let (Some(ci), Some(pos)) =
                                (self.quad_drag_corner, resp.interact_pointer_pos())
                            {
                                let clamped = img_rect.clamp(pos);
                                let nx = ((clamped.x - img_rect.left())
                                    / img_rect.width().max(1.0))
                                .clamp(0.0, 1.0);
                                let ny = ((clamped.y - img_rect.top())
                                    / img_rect.height().max(1.0))
                                .clamp(0.0, 1.0);
                                self.editing_quad.set_corner(ci, Point2::new(nx, ny));
                                pts[ci] = to_screen(self.editing_quad.corners()[ci]);
                            }
                        } else if resp.drag_stopped() {
                            self.quad_drag_corner = None;
                        }

                        if resp.hovered() && self.quad_drag_corner.is_none() {
                            let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
                            if scroll.abs() > 0.5 {
                                let cur = self.zoom_factor.unwrap_or(1.0);
                                let factor = if scroll > 0.0 { 1.1 } else { 1.0 / 1.1 };
                                self.zoom_factor = Some((cur * factor).clamp(0.25, 4.0));
                            }
                        }

                        let hover_corner = ctx
                            .input(|i| i.pointer.hover_pos())
                            .and_then(|pos| {
                                pts.iter()
                                    .enumerate()
                                    .filter_map(|(i, p)| {
                                        let d = p.distance(pos);
                                        (d <= 22.0).then_some((i, d))
                                    })
                                    .min_by(|a, b| a.1.total_cmp(&b.1))
                                    .map(|(i, _)| i)
                            });

                        let edge_stroke = egui::Stroke::new(2.5_f32, ACCENT_BLUE);
                        for i in 0..4 {
                            ui.painter()
                                .line_segment([pts[i], pts[(i + 1) % 4]], edge_stroke);
                        }
                        for (i, &p) in pts.iter().enumerate() {
                            let active =
                                self.quad_drag_corner == Some(i) || hover_corner == Some(i);
                            let radius = if active { 11.0 } else { 9.0 };
                            ui.painter().circle_filled(
                                p,
                                radius,
                                if active { ACCENT_BLUE } else { BG_CARD },
                            );
                            ui.painter().circle_stroke(
                                p,
                                radius,
                                egui::Stroke::new(2.5_f32, ACCENT_BLUE),
                            );
                            if !active {
                                ui.painter().circle_filled(p, 3.0, ACCENT_BLUE);
                            }
                        }

                        // Magnifier glass loupe beside the actively dragged corner
                        if let Some(ci) = self.quad_drag_corner {
                            let updated_corners = self.editing_quad.corners();
                            let pt = updated_corners[ci];
                            let focus_pos = pts[ci];
                            let loupe_size = 152.0_f32;
                            let pad = 12.0_f32;

                            let lx = if focus_pos.x > canvas_rect.center().x {
                                (focus_pos.x - loupe_size - 34.0).max(canvas_rect.left() + pad)
                            } else {
                                (focus_pos.x + 34.0).min(canvas_rect.right() - loupe_size - pad)
                            };
                            let ly = if focus_pos.y > canvas_rect.center().y {
                                (focus_pos.y - loupe_size - 34.0).max(canvas_rect.top() + pad)
                            } else {
                                (focus_pos.y + 34.0).min(canvas_rect.bottom() - loupe_size - pad)
                            };
                            let loupe_rect = egui::Rect::from_min_size(
                                egui::pos2(lx, ly),
                                egui::vec2(loupe_size, loupe_size),
                            );

                            let loupe_shadow =
                                loupe_rect.expand(4.0).translate(egui::vec2(0.0, 3.0));
                            ui.painter().rect_filled(
                                loupe_shadow,
                                12.0,
                                egui::Color32::from_rgba_unmultiplied(15, 23, 42, 48),
                            );
                            ui.painter().rect_filled(loupe_rect, 10.0, BG_CANVAS);

                            // Undistorted 1:1 zoomed UV region centered on the dragged corner
                            let zoom_span_px =
                                (tex_size.x.min(tex_size.y) * 0.14).clamp(48.0, 140.0);
                            let half_u = (zoom_span_px * 0.5) / tex_size.x.max(1.0);
                            let half_v = (zoom_span_px * 0.5) / tex_size.y.max(1.0);
                            let u0 = pt.x - half_u;
                            let u1 = pt.x + half_u;
                            let v0 = pt.y - half_v;
                            let v1 = pt.y + half_v;

                            let cu0 = u0.max(0.0);
                            let cu1 = u1.min(1.0);
                            let cv0 = v0.max(0.0);
                            let cv1 = v1.min(1.0);

                            let clipped = ui.painter().with_clip_rect(loupe_rect);
                            if cu1 > cu0 && cv1 > cv0 {
                                let du = (u1 - u0).max(1e-5);
                                let dv = (v1 - v0).max(1e-5);
                                let draw_rect = egui::Rect::from_min_max(
                                    egui::pos2(
                                        loupe_rect.left()
                                            + ((cu0 - u0) / du) * loupe_rect.width(),
                                        loupe_rect.top()
                                            + ((cv0 - v0) / dv) * loupe_rect.height(),
                                    ),
                                    egui::pos2(
                                        loupe_rect.left()
                                            + ((cu1 - u0) / du) * loupe_rect.width(),
                                        loupe_rect.top()
                                            + ((cv1 - v0) / dv) * loupe_rect.height(),
                                    ),
                                );
                                let uv = egui::Rect::from_min_max(
                                    egui::pos2(cu0, cv0),
                                    egui::pos2(cu1, cv1),
                                );
                                clipped.image(tex_id, draw_rect, uv, egui::Color32::WHITE);
                            }

                            // Draw zoomed edge rays converging at the loupe center
                            let lc = loupe_rect.center();
                            let to_loupe = |q: Point2| {
                                egui::pos2(
                                    lc.x + ((q.x - pt.x) / (2.0 * half_u).max(1e-5))
                                        * loupe_rect.width(),
                                    lc.y + ((q.y - pt.y) / (2.0 * half_v).max(1e-5))
                                        * loupe_rect.height(),
                                )
                            };
                            let prev_pt = to_loupe(updated_corners[(ci + 3) % 4]);
                            let next_pt = to_loupe(updated_corners[(ci + 1) % 4]);
                            clipped.line_segment(
                                [lc, prev_pt],
                                egui::Stroke::new(2.0_f32, ACCENT_BLUE),
                            );
                            clipped.line_segment(
                                [lc, next_pt],
                                egui::Stroke::new(2.0_f32, ACCENT_BLUE),
                            );

                            // Precision target crosshair at the exact corner pixel
                            let gap = 5.0_f32;
                            let arm = 18.0_f32;
                            let white_halo = egui::Stroke::new(3.0_f32, egui::Color32::WHITE);
                            let cross_red = egui::Stroke::new(
                                1.6_f32,
                                egui::Color32::from_rgb(220, 38, 38),
                            );
                            for stroke in [white_halo, cross_red] {
                                clipped.line_segment(
                                    [lc - egui::vec2(arm, 0.0), lc - egui::vec2(gap, 0.0)],
                                    stroke,
                                );
                                clipped.line_segment(
                                    [lc + egui::vec2(gap, 0.0), lc + egui::vec2(arm, 0.0)],
                                    stroke,
                                );
                                clipped.line_segment(
                                    [lc - egui::vec2(0.0, arm), lc - egui::vec2(0.0, gap)],
                                    stroke,
                                );
                                clipped.line_segment(
                                    [lc + egui::vec2(0.0, gap), lc + egui::vec2(0.0, arm)],
                                    stroke,
                                );
                            }
                            clipped.circle_stroke(lc, gap, white_halo);
                            clipped.circle_stroke(lc, gap, cross_red);

                            // Outer border and corner label badge
                            ui.painter().rect_stroke(
                                loupe_rect,
                                10.0,
                                egui::Stroke::new(2.5_f32, ACCENT_BLUE),
                                egui::StrokeKind::Outside,
                            );
                            let corner_names =
                                ["Top-Left", "Top-Right", "Bottom-Right", "Bottom-Left"];
                            let badge_rect = egui::Rect::from_min_size(
                                loupe_rect.left_top() + egui::vec2(6.0, 6.0),
                                egui::vec2(78.0, 18.0),
                            );
                            ui.painter().rect_filled(badge_rect, 6.0, ACCENT_BLUE);
                            ui.painter().text(
                                badge_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                corner_names[ci],
                                egui::FontId::proportional(11.0),
                                egui::Color32::WHITE,
                            );
                        }
                    } else {
                        if resp.dragged() && self.zoom_factor.is_some() {
                            self.pan_offset += resp.drag_delta();
                        }
                        if resp.hovered() {
                            let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
                            if scroll.abs() > 0.5 {
                                let cur = self.zoom_factor.unwrap_or(1.0);
                                let factor = if scroll > 0.0 { 1.1 } else { 1.0 / 1.1 };
                                self.zoom_factor = Some((cur * factor).clamp(0.25, 4.0));
                            }
                        }
                    }

                    // Left / Right side page-turn buttons when multiple pages are present
                    if self.pages.len() > 1 {
                        let btn_size = egui::vec2(42.0, 42.0);
                        let cy = canvas_rect.center().y;

                        // Previous page button (left side)
                        let can_prev = self.current_page > 0;
                        let prev_rect = egui::Rect::from_center_size(
                            egui::pos2(canvas_rect.left() + 28.0, cy),
                            btn_size,
                        );
                        let prev_resp = ui.interact(
                            prev_rect,
                            egui::Id::new("page_prev_side_btn"),
                            if can_prev {
                                egui::Sense::click()
                            } else {
                                egui::Sense::hover()
                            },
                        );
                        let prev_fill = if !can_prev {
                            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 160)
                        } else if prev_resp.hovered() {
                            ACCENT_BLUE_TINT
                        } else {
                            BG_CARD
                        };
                        ui.painter()
                            .circle_filled(prev_rect.center(), 21.0, prev_fill);
                        ui.painter().circle_stroke(
                            prev_rect.center(),
                            21.0,
                            egui::Stroke::new(
                                1.0_f32,
                                if can_prev && prev_resp.hovered() {
                                    ACCENT_BLUE
                                } else {
                                    BORDER_SUBTLE
                                },
                            ),
                        );
                        Self::paint_chevron_left(
                            ui.painter(),
                            prev_rect,
                            if can_prev {
                                TEXT_DARK
                            } else {
                                TEXT_MUTED.gamma_multiply(0.45)
                            },
                        );
                        if can_prev && prev_resp.on_hover_text("Previous Page").clicked() {
                            self.current_page -= 1;
                            self.crop_mode = false;
                            self.quad_crop_mode = false;
                            self.quad_drag_corner = None;
                        }

                        // Next page button (right side)
                        let can_next = self.current_page + 1 < self.pages.len();
                        let next_rect = egui::Rect::from_center_size(
                            egui::pos2(canvas_rect.right() - 28.0, cy),
                            btn_size,
                        );
                        let next_resp = ui.interact(
                            next_rect,
                            egui::Id::new("page_next_side_btn"),
                            if can_next {
                                egui::Sense::click()
                            } else {
                                egui::Sense::hover()
                            },
                        );
                        let next_fill = if !can_next {
                            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 160)
                        } else if next_resp.hovered() {
                            ACCENT_BLUE_TINT
                        } else {
                            BG_CARD
                        };
                        ui.painter()
                            .circle_filled(next_rect.center(), 21.0, next_fill);
                        ui.painter().circle_stroke(
                            next_rect.center(),
                            21.0,
                            egui::Stroke::new(
                                1.0_f32,
                                if can_next && next_resp.hovered() {
                                    ACCENT_BLUE
                                } else {
                                    BORDER_SUBTLE
                                },
                            ),
                        );
                        Self::paint_chevron_right(
                            ui.painter(),
                            next_rect,
                            if can_next {
                                TEXT_DARK
                            } else {
                                TEXT_MUTED.gamma_multiply(0.45)
                            },
                        );
                        if can_next && next_resp.on_hover_text("Next Page").clicked() {
                            self.current_page += 1;
                            self.crop_mode = false;
                            self.quad_crop_mode = false;
                            self.quad_drag_corner = None;
                        }
                    }
                } else {
                    let is_busy = self.is_hardware_busy();
                    let empty_resp = ui
                        .interact(
                            canvas_rect,
                            egui::Id::new("empty_canvas_open_target"),
                            egui::Sense::click(),
                        )
                        .on_hover_text("Double-click to open a PDF or image file");
                    let mut open_clicked = false;

                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(canvas_rect), |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(canvas_rect.height() * 0.28);
                                ui.heading("Place a document on the scanner glass");
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(
                                        "Default: 600 DPI • Grayscale • Bank Passbook Auto-Enhance",
                                    )
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(4.0);
                                ui.label("Click \"Scan Page\" on the right to preview it here.");
                                ui.add_space(12.0);
                                let open_btn = egui::Button::new(
                                    egui::RichText::new("Open PDF / Image...")
                                        .size(13.5)
                                        .strong()
                                        .color(ACCENT_BLUE),
                                )
                                .fill(BG_CARD)
                                .stroke(egui::Stroke::new(1.2_f32, ACCENT_BLUE))
                                .corner_radius(18.0)
                                .min_size(egui::vec2(200.0, 36.0));
                                if ui.add_enabled(!is_busy, open_btn).clicked() {
                                    open_clicked = true;
                                }
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(
                                        "Or drag & drop, or double-click here to open an existing file.",
                                    )
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                                );
                            });
                        });
                    });

                    if open_clicked || empty_resp.double_clicked() {
                        self.open_file_dialog(ctx.clone());
                    }
                }

                // Bottom floating multi-page navigation + metadata pill
                let pill_rect = egui::Rect::from_min_max(
                    egui::pos2(full_avail.min.x, canvas_rect.max.y + 4.0),
                    full_avail.max,
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(pill_rect), |ui| {
                    let dpi_val = self
                        .active_page()
                        .map(|p| p.dpi)
                        .unwrap_or_else(|| self.settings.scan_dpi.as_u32());
                    let total_pages = self.pages.len().max(1);
                    let cur_num = if self.pages.is_empty() {
                        1
                    } else {
                        self.current_page + 1
                    };
                    let info_text = format!(
                        "Page {cur_num} of {total_pages}  •  {dpi_val} DPI  •  {}  •  {}",
                        self.settings.paper_size.label(),
                        self.settings.scan_color.label()
                    );
                    let extra_w = if self.pages.len() > 1 {
                        145.0
                    } else if !self.pages.is_empty() {
                        75.0
                    } else {
                        0.0
                    };
                    let est_w = (info_text.len() as f32 * 6.5 + 32.0 + extra_w)
                        .min(ui.available_width() - 24.0);
                    let side_pad = ((ui.available_width() - est_w) * 0.5).max(0.0);

                    ui.horizontal(|ui| {
                        ui.add_space(side_pad);
                        egui::Frame::new()
                            .fill(BG_CARD)
                            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .corner_radius(16.0)
                            .inner_margin(egui::Margin::symmetric(14, 4))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if self.pages.len() > 1
                                        && ui
                                            .add_enabled(
                                                self.current_page > 0,
                                                egui::Button::new("<").frame(false),
                                            )
                                            .clicked()
                                    {
                                        self.current_page -= 1;
                                        self.crop_mode = false;
                                        self.quad_crop_mode = false;
                                        self.quad_drag_corner = None;
                                    }
                                    ui.label(
                                        egui::RichText::new(&info_text)
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                    );
                                    if self.pages.len() > 1
                                        && ui
                                            .add_enabled(
                                                self.current_page + 1 < self.pages.len(),
                                                egui::Button::new(">").frame(false),
                                            )
                                            .clicked()
                                    {
                                        self.current_page += 1;
                                        self.crop_mode = false;
                                        self.quad_crop_mode = false;
                                        self.quad_drag_corner = None;
                                    }
                                    if !self.pages.is_empty() {
                                        ui.separator();
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new("Remove").size(11.5).color(
                                                        egui::Color32::from_rgb(185, 45, 45),
                                                    ),
                                                )
                                                .frame(false),
                                            )
                                            .clicked()
                                        {
                                            self.pages.remove(self.current_page);
                                            if self.current_page >= self.pages.len()
                                                && !self.pages.is_empty()
                                            {
                                                self.current_page = self.pages.len() - 1;
                                            }
                                            self.crop_mode = false;
                                            self.quad_crop_mode = false;
                                            self.quad_drag_corner = None;
                                        }
                                    }
                                });
                            });
                    });
                });
            });
    }

    fn paint_preset_side_illustration(
        painter: &egui::Painter,
        rect: egui::Rect,
        kind: PresetKind,
        slot_num: u8,
        accent: egui::Color32,
    ) {
        let card_rect = match kind {
            PresetKind::IdCardTwoSide => {
                egui::Rect::from_center_size(rect.center(), egui::vec2(106.0, 66.0))
            }
            PresetKind::BigAadhaarColumns => {
                egui::Rect::from_center_size(rect.center(), egui::vec2(54.0, 76.0))
            }
        };

        painter.rect_filled(
            card_rect.translate(egui::vec2(0.0, 2.0)),
            6.0,
            egui::Color32::from_rgba_unmultiplied(15, 23, 42, 18),
        );
        painter.rect_filled(card_rect, 6.0, BG_CARD);
        painter.rect_stroke(
            card_rect,
            6.0,
            egui::Stroke::new(1.2_f32, accent.gamma_multiply(0.7)),
            egui::StrokeKind::Inside,
        );

        let muted_bar = egui::Color32::from_rgb(203, 213, 225);
        let soft_accent = accent.gamma_multiply(0.22);

        match kind {
            PresetKind::IdCardTwoSide => {
                // Top header bar
                let hdr = egui::Rect::from_min_max(
                    card_rect.min + egui::vec2(6.0, 6.0),
                    egui::pos2(card_rect.max.x - 6.0, card_rect.min.y + 15.0),
                );
                painter.rect_filled(hdr, 2.5, soft_accent);

                if slot_num == 1 {
                    // Front ID: Photo on left, detail bars on right
                    let photo = egui::Rect::from_min_size(
                        card_rect.min + egui::vec2(8.0, 21.0),
                        egui::vec2(24.0, 30.0),
                    );
                    painter.rect_filled(photo, 3.0, soft_accent);
                    painter.circle_filled(
                        photo.center() - egui::vec2(0.0, 4.0),
                        5.0,
                        accent.gamma_multiply(0.55),
                    );
                    painter.rect_filled(
                        egui::Rect::from_center_size(
                            photo.center() + egui::vec2(0.0, 8.0),
                            egui::vec2(14.0, 7.0),
                        ),
                        3.0,
                        accent.gamma_multiply(0.55),
                    );
                    for (i, w_frac) in [0.95_f32, 0.72, 0.84, 0.58].iter().enumerate() {
                        let y = card_rect.min.y + 23.0 + i as f32 * 8.0;
                        let x0 = card_rect.min.x + 38.0;
                        let max_w = card_rect.max.x - 8.0 - x0;
                        painter.line_segment(
                            [egui::pos2(x0, y), egui::pos2(x0 + max_w * *w_frac, y)],
                            egui::Stroke::new(3.0_f32, muted_bar),
                        );
                    }
                } else {
                    // Back ID: Address lines on left, QR code box on right
                    for (i, w_frac) in [0.92_f32, 0.80, 0.88, 0.60].iter().enumerate() {
                        let y = card_rect.min.y + 23.0 + i as f32 * 8.0;
                        let x0 = card_rect.min.x + 8.0;
                        let max_w = 50.0;
                        painter.line_segment(
                            [egui::pos2(x0, y), egui::pos2(x0 + max_w * *w_frac, y)],
                            egui::Stroke::new(3.0_f32, muted_bar),
                        );
                    }
                    let qr = egui::Rect::from_min_size(
                        egui::pos2(card_rect.max.x - 34.0, card_rect.min.y + 21.0),
                        egui::vec2(26.0, 26.0),
                    );
                    painter.rect_filled(qr, 2.5, soft_accent);
                    painter.rect_stroke(
                        qr.shrink(4.0),
                        1.0,
                        egui::Stroke::new(1.5_f32, accent.gamma_multiply(0.6)),
                        egui::StrokeKind::Inside,
                    );
                }
            }
            PresetKind::BigAadhaarColumns => {
                // Tall strip: header + photo/QR + vertical column lines
                let hdr = egui::Rect::from_min_max(
                    card_rect.min + egui::vec2(5.0, 5.0),
                    egui::pos2(card_rect.max.x - 5.0, card_rect.min.y + 12.0),
                );
                painter.rect_filled(hdr, 2.0, soft_accent);
                let box_top = egui::Rect::from_min_size(
                    card_rect.min + egui::vec2(7.0, 17.0),
                    egui::vec2(
                        card_rect.width() - 14.0,
                        if slot_num == 1 { 24.0 } else { 28.0 },
                    ),
                );
                painter.rect_filled(box_top, 3.0, soft_accent);
                for i in 0..3 {
                    let y = box_top.max.y + 7.0 + i as f32 * 6.5;
                    painter.line_segment(
                        [
                            egui::pos2(card_rect.min.x + 7.0, y),
                            egui::pos2(card_rect.max.x - 7.0, y),
                        ],
                        egui::Stroke::new(2.5_f32, muted_bar),
                    );
                }
            }
        }
    }

    fn draw_presets_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("ID & Document Presets")
                        .strong()
                        .size(20.0)
                        .color(TEXT_DARK),
                );
                ui.label(
                    egui::RichText::new(
                        "Scan or load two sides, auto-crop them cleanly, and combine onto a single A4 page.",
                    )
                    .size(12.5)
                    .color(TEXT_MUTED),
                );
            });
            let has_any_side = self.preset_side1.is_some() || self.preset_side2.is_some();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("Back to Workspace")
                                .color(egui::Color32::WHITE)
                                .strong(),
                        )
                        .fill(ACCENT_BLUE)
                        .corner_radius(16.0)
                        .min_size(egui::vec2(142.0, 32.0)),
                    )
                    .clicked()
                {
                    self.active_view = RailView::Workspace;
                }
                if ui
                    .add_enabled(
                        has_any_side && !self.is_hardware_busy(),
                        egui::Button::new(
                            egui::RichText::new("Clear All")
                                .color(egui::Color32::from_rgb(185, 45, 45))
                                .strong(),
                        )
                        .fill(BG_CARD)
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            egui::Color32::from_rgb(220, 170, 170),
                        ))
                        .corner_radius(16.0)
                        .min_size(egui::vec2(96.0, 32.0)),
                    )
                    .clicked()
                {
                    self.preset_side1 = None;
                    self.preset_side2 = None;
                    self.status_message = "Cleared all preset sides.".to_owned();
                }
                if !self.pages.is_empty()
                    && ui
                        .add(
                            egui::Button::new("Use Workspace Pages")
                                .fill(BG_CARD)
                                .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                .corner_radius(16.0)
                                .min_size(egui::vec2(148.0, 32.0)),
                        )
                        .clicked()
                {
                    self.sync_presets_from_workspace_if_empty(ctx, true);
                }
            });
        });

        ui.add_space(12.0);

        let is_busy = self.is_hardware_busy();
        let can_scan = !is_busy && self.selected_scanner.is_some();
        let mut scan_slot: Option<ScanTarget> = None;
        let mut open_slot: Option<ScanTarget> = None;
        let mut rotate_slot: Option<u8> = None;
        let mut clear_slot: Option<u8> = None;
        let mut do_compose = false;

        egui::ScrollArea::vertical().show(ui, |ui| {
            let total_w = ui.available_width().max(640.0);
            let show_side_preview = total_w >= 860.0;
            let left_w = if show_side_preview {
                (total_w * 0.68).clamp(560.0, 740.0)
            } else {
                total_w
            };
            let right_w = if show_side_preview {
                (total_w - left_w - 14.0).max(220.0)
            } else {
                0.0
            };

            ui.horizontal_top(|ui| {
                // LEFT MAIN WORKFLOW COLUMN
                ui.vertical(|ui| {
                    ui.set_width(left_w);

                    // Step 1: Equal 2-column Preset Selector Cards
                    ui.columns(2, |cols| {
                        let cards = [
                            (
                                PresetKind::IdCardTwoSide,
                                "ID Card — PAN / Voter / DL",
                                "Auto-crops Front & Back and places them Top & Middle on one A4 page.",
                                false,
                            ),
                            (
                                PresetKind::BigAadhaarColumns,
                                "Big Aadhaar — Column-Wise",
                                "Auto-crops both sides and arranges them side-by-side in 2 columns.",
                                true,
                            ),
                        ];

                        for (col_idx, (kind, title, desc, is_cols)) in cards.into_iter().enumerate()
                        {
                            let ui = &mut cols[col_idx];
                            let active = self.preset_kind == kind;
                            let frame = egui::Frame::new()
                                .fill(if active { ACCENT_BLUE_TINT } else { BG_CARD })
                                .stroke(egui::Stroke::new(
                                    if active { 1.6_f32 } else { 1.0_f32 },
                                    if active { ACCENT_BLUE } else { BORDER_SUBTLE },
                                ))
                                .corner_radius(14.0)
                                .inner_margin(12.0);

                            let resp = frame.show(ui, |ui| {
                                ui.style_mut().interaction.selectable_labels = false;
                                ui.set_min_height(76.0);
                                ui.horizontal(|ui| {
                                    let (diag_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(38.0, 52.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().rect_filled(diag_rect, 4.0, BG_CARD);
                                    ui.painter().rect_stroke(
                                        diag_rect,
                                        4.0,
                                        egui::Stroke::new(1.0_f32, BORDER_SUBTLE),
                                        egui::StrokeKind::Inside,
                                    );
                                    let box_fill = if active {
                                        ACCENT_BLUE
                                    } else {
                                        egui::Color32::from_rgb(148, 163, 184)
                                    };
                                    if is_cols {
                                        let r1 = egui::Rect::from_min_size(
                                            diag_rect.min + egui::vec2(5.0, 7.0),
                                            egui::vec2(12.0, 38.0),
                                        );
                                        let r2 = egui::Rect::from_min_size(
                                            diag_rect.min + egui::vec2(21.0, 7.0),
                                            egui::vec2(12.0, 38.0),
                                        );
                                        ui.painter().rect_filled(r1, 2.0, box_fill);
                                        ui.painter().rect_filled(r2, 2.0, box_fill);
                                    } else {
                                        let r1 = egui::Rect::from_min_size(
                                            diag_rect.min + egui::vec2(7.0, 7.0),
                                            egui::vec2(24.0, 14.0),
                                        );
                                        let r2 = egui::Rect::from_min_size(
                                            diag_rect.min + egui::vec2(7.0, 25.0),
                                            egui::vec2(24.0, 14.0),
                                        );
                                        ui.painter().rect_filled(r1, 2.0, box_fill);
                                        ui.painter().rect_filled(r2, 2.0, box_fill);
                                    }

                                    ui.add_space(6.0);
                                    ui.vertical(|ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(title)
                                                    .strong()
                                                    .size(13.5)
                                                    .color(if active {
                                                        ACCENT_BLUE
                                                    } else {
                                                        TEXT_DARK
                                                    }),
                                            );
                                            if active {
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.colored_label(
                                                            ACCENT_BLUE,
                                                            egui::RichText::new("Selected")
                                                                .size(11.0)
                                                                .strong(),
                                                        );
                                                    },
                                                );
                                            }
                                        });
                                        ui.add_space(2.0);
                                        ui.label(
                                            egui::RichText::new(desc).size(11.5).color(TEXT_MUTED),
                                        );
                                    });
                                });
                            });

                            if resp
                                .response
                                .interact(egui::Sense::click())
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                self.preset_kind = kind;
                            }
                        }
                    });

                    ui.add_space(12.0);

                    // Step 2: Equal 2-column Side 1 & Side 2 Cards
                    ui.columns(2, |cols| {
                        for slot_num in [1u8, 2u8] {
                            let ui = &mut cols[(slot_num - 1) as usize];
                            let (title, hint, target) = match (self.preset_kind, slot_num) {
                                (PresetKind::IdCardTwoSide, 1) => (
                                    "Side 1 — Front (Top)",
                                    "Place ID card Front side on glass",
                                    ScanTarget::PresetSlot1,
                                ),
                                (PresetKind::IdCardTwoSide, _) => (
                                    "Side 2 — Back (Middle)",
                                    "Flip card & place Back side on glass",
                                    ScanTarget::PresetSlot2,
                                ),
                                (PresetKind::BigAadhaarColumns, 1) => (
                                    "Side 1 — Left Column",
                                    "Place Aadhaar Left / Front strip on glass",
                                    ScanTarget::PresetSlot1,
                                ),
                                (PresetKind::BigAadhaarColumns, _) => (
                                    "Side 2 — Right Column",
                                    "Place Aadhaar Right / Back strip on glass",
                                    ScanTarget::PresetSlot2,
                                ),
                            };

                            Self::card_frame().show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        egui::RichText::new(title)
                                            .strong()
                                            .size(14.5)
                                            .color(TEXT_DARK),
                                    );
                                    ui.add_space(8.0);

                                    let slot_ref = if slot_num == 1 {
                                        self.preset_side1.as_ref()
                                    } else {
                                        self.preset_side2.as_ref()
                                    };

                                    if let Some(slot) = slot_ref {
                                        egui::Frame::new()
                                            .fill(BG_CANVAS)
                                            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .corner_radius(10.0)
                                            .inner_margin(10.0)
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.set_min_height(152.0);
                                                ui.vertical_centered(|ui| {
                                                    let active_thumb = if self.preset_auto_crop {
                                                        slot.cropped_thumbnail
                                                            .as_ref()
                                                            .or(slot.thumbnail.as_ref())
                                                    } else {
                                                        slot.thumbnail.as_ref()
                                                    };
                                                    if let Some(tex) = active_thumb {
                                                        let ts = tex.size_vec2();
                                                        let s = (210.0 / ts.x.max(1.0))
                                                            .min(126.0 / ts.y.max(1.0))
                                                            .min(1.0);
                                                        ui.image((tex.id(), ts * s));
                                                    }
                                                    ui.add_space(4.0);
                                                    ui.label(
                                                        egui::RichText::new(&slot.source_label)
                                                            .size(11.5)
                                                            .color(TEXT_MUTED),
                                                    );
                                                });
                                            });
                                        ui.add_space(8.0);
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            let btn_w =
                                                ((ui.available_width() - 18.0) / 4.0).max(58.0);
                                            let rot_btn = egui::Button::new(
                                                egui::RichText::new("Rotate 90").size(12.0),
                                            )
                                            .fill(BG_CARD)
                                            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .corner_radius(14.0)
                                            .min_size(egui::vec2(btn_w, 28.0));
                                            if ui.add_enabled(!is_busy, rot_btn).clicked() {
                                                rotate_slot = Some(slot_num);
                                            }

                                            let rescan_btn = egui::Button::new(
                                                egui::RichText::new("Rescan")
                                                    .size(12.0)
                                                    .strong()
                                                    .color(ACCENT_BLUE),
                                            )
                                            .fill(ACCENT_BLUE_TINT)
                                            .stroke(egui::Stroke::new(
                                                1.0_f32,
                                                ACCENT_BLUE.gamma_multiply(0.35),
                                            ))
                                            .corner_radius(14.0)
                                            .min_size(egui::vec2(btn_w, 28.0));
                                            if ui.add_enabled(can_scan, rescan_btn).clicked() {
                                                scan_slot = Some(target);
                                            }

                                            let open_btn = egui::Button::new(
                                                egui::RichText::new("Open File").size(12.0),
                                            )
                                            .fill(BG_CARD)
                                            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .corner_radius(14.0)
                                            .min_size(egui::vec2(btn_w, 28.0));
                                            if ui.add_enabled(!is_busy, open_btn).clicked() {
                                                open_slot = Some(target);
                                            }

                                            let clear_btn = egui::Button::new(
                                                egui::RichText::new("Clear")
                                                    .size(12.0)
                                                    .color(egui::Color32::from_rgb(185, 45, 45)),
                                            )
                                            .fill(BG_CARD)
                                            .stroke(egui::Stroke::new(
                                                1.0_f32,
                                                egui::Color32::from_rgb(225, 185, 185),
                                            ))
                                            .corner_radius(14.0)
                                            .min_size(egui::vec2(btn_w, 28.0));
                                            if ui.add_enabled(!is_busy, clear_btn).clicked() {
                                                clear_slot = Some(slot_num);
                                            }
                                        });
                                    } else {
                                        egui::Frame::new()
                                            .fill(BG_CANVAS)
                                            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .corner_radius(10.0)
                                            .inner_margin(12.0)
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.set_min_height(184.0);
                                                ui.vertical_centered(|ui| {
                                                    ui.add_space(16.0);
                                                    let (illus_rect, _) = ui.allocate_exact_size(
                                                        egui::vec2(140.0, 82.0),
                                                        egui::Sense::hover(),
                                                    );
                                                    Self::paint_preset_side_illustration(
                                                        ui.painter(),
                                                        illus_rect,
                                                        self.preset_kind,
                                                        slot_num,
                                                        ACCENT_BLUE,
                                                    );
                                                    ui.add_space(6.0);
                                                    ui.label(
                                                        egui::RichText::new(hint)
                                                            .size(12.0)
                                                            .color(TEXT_MUTED),
                                                    );
                                                    ui.add_space(8.0);
                                                    ui.horizontal(|ui| {
                                                        let row_w = 212.0;
                                                        ui.add_space(
                                                            ((ui.available_width() - row_w) * 0.5)
                                                                .max(0.0),
                                                        );
                                                        if ui
                                                            .add_enabled(
                                                                can_scan,
                                                                egui::Button::new(
                                                                    egui::RichText::new(format!(
                                                                        "Scan Side {slot_num}"
                                                                    ))
                                                                    .color(egui::Color32::WHITE)
                                                                    .strong(),
                                                                )
                                                                .fill(ACCENT_BLUE)
                                                                .corner_radius(14.0)
                                                                .min_size(egui::vec2(106.0, 30.0)),
                                                            )
                                                            .clicked()
                                                        {
                                                            scan_slot = Some(target);
                                                        }
                                                        if ui
                                                            .add_enabled(
                                                                !is_busy,
                                                                egui::Button::new("Open File...")
                                                                    .corner_radius(14.0)
                                                                    .min_size(egui::vec2(
                                                                        98.0, 30.0,
                                                                    )),
                                                            )
                                                            .clicked()
                                                        {
                                                            open_slot = Some(target);
                                                        }
                                                    });
                                                });
                                            });
                                    }
                                });
                            });
                        }
                    });

                    ui.add_space(12.0);

                    // Step 3: Full-width Layout & Crop Options Card
                    Self::card_frame().show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                egui::RichText::new("Layout & Crop Options")
                                    .strong()
                                    .size(14.5)
                                    .color(TEXT_DARK),
                            );
                            ui.add_space(8.0);

                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(
                                    &mut self.preset_auto_crop,
                                    "Auto-crop empty glass around each side",
                                );
                                ui.add_space(14.0);
                                ui.checkbox(
                                    &mut self.preset_enhance,
                                    "Enhance text & colours (sharp photocopy)",
                                );
                            });

                            ui.add_space(8.0);
                            match self.preset_kind {
                                PresetKind::IdCardTwoSide => {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            egui::RichText::new("Card Size:").color(TEXT_MUTED),
                                        );
                                        if Self::pill_toggle(
                                            ui,
                                            self.preset_id_size == IdCardSize::Standard,
                                            "Standard (Top & Middle)",
                                            158.0,
                                        ) {
                                            self.preset_id_size = IdCardSize::Standard;
                                        }
                                        if Self::pill_toggle(
                                            ui,
                                            self.preset_id_size == IdCardSize::Large,
                                            "Large (Extra Clear)",
                                            142.0,
                                        ) {
                                            self.preset_id_size = IdCardSize::Large;
                                        }
                                        ui.add_space(10.0);
                                        ui.checkbox(
                                            &mut self.preset_auto_landscape,
                                            "Auto-rotate vertical cards horizontally",
                                        );
                                    });
                                }
                                PresetKind::BigAadhaarColumns => {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            egui::RichText::new("Column Page:").color(TEXT_MUTED),
                                        );
                                        for (orient, label) in [
                                            (AadhaarOrientation::Auto, "Auto"),
                                            (AadhaarOrientation::Portrait, "Portrait Columns"),
                                            (AadhaarOrientation::Landscape, "Landscape Columns"),
                                        ] {
                                            if Self::pill_toggle(
                                                ui,
                                                self.preset_aadhaar_orient == orient,
                                                label,
                                                138.0,
                                            ) {
                                                self.preset_aadhaar_orient = orient;
                                            }
                                        }
                                    });
                                }
                            }

                            ui.add_space(12.0);
                            ui.horizontal_wrapped(|ui| {
                                let can_compose = self.preset_side1.is_some() && !is_busy;
                                let btn_label = if self.composing_preset {
                                    "Creating Combined Page..."
                                } else if self.preset_side2.is_some() {
                                    "Create Combined A4 Page (2 Sides)"
                                } else {
                                    "Place Side 1 on A4 Page"
                                };
                                let compose_btn = egui::Button::new(
                                    egui::RichText::new(btn_label)
                                        .size(14.5)
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                )
                                .fill(ACCENT_GREEN)
                                .corner_radius(18.0)
                                .min_size(egui::vec2(260.0, 38.0));

                                if self.composing_preset {
                                    ui.spinner();
                                }
                                if ui.add_enabled(can_compose, compose_btn).clicked() {
                                    do_compose = true;
                                }
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(
                                        "Opens in Workspace ready to review, Print, or Save as PDF.",
                                    )
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                                );
                            });
                        });
                    });
                });

                // RIGHT COLUMN: Live Visual A4 Page Layout Diagram
                if show_side_preview {
                    ui.add_space(14.0);
                    ui.vertical(|ui| {
                        ui.set_width(right_w);
                        Self::card_frame().show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    egui::RichText::new("A4 Page Output Preview")
                                        .strong()
                                        .size(14.5)
                                        .color(TEXT_DARK),
                                );
                                ui.label(
                                    egui::RichText::new(match self.preset_kind {
                                        PresetKind::IdCardTwoSide => {
                                            "Front placed at Top, Back in Middle"
                                        }
                                        PresetKind::BigAadhaarColumns => {
                                            "Both Aadhaar sides placed side-by-side"
                                        }
                                    })
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(12.0);

                                let is_landscape = self.preset_kind
                                    == PresetKind::BigAadhaarColumns
                                    && self.preset_aadhaar_orient == AadhaarOrientation::Landscape;

                                let (sheet_w, sheet_h) = if is_landscape {
                                    let w = (right_w - 36.0).min(260.0);
                                    (w, w / 1.414)
                                } else {
                                    let w = (right_w - 56.0).min(218.0);
                                    (w, w * 1.414)
                                };

                                ui.vertical_centered(|ui| {
                                    let (page_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(sheet_w, sheet_h),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().rect_filled(
                                        page_rect.expand(3.0).translate(egui::vec2(0.0, 3.0)),
                                        5.0,
                                        egui::Color32::from_rgba_unmultiplied(15, 23, 42, 24),
                                    );
                                    ui.painter().rect_filled(page_rect, 4.0, BG_CARD);
                                    ui.painter().rect_stroke(
                                        page_rect,
                                        4.0,
                                        egui::Stroke::new(1.0_f32, BORDER_SUBTLE),
                                        egui::StrokeKind::Inside,
                                    );

                                    let draw_slot_preview =
                                        |slot: Option<&PresetSlot>,
                                         r: egui::Rect,
                                         tag: &str,
                                         slot_num: u8| {
                                            if let Some(s) = slot {
                                                let force_land = self.preset_kind
                                                    == PresetKind::IdCardTwoSide
                                                    && self.preset_auto_landscape;
                                                let active_tex = if self.preset_auto_crop {
                                                    if force_land {
                                                        s.cropped_landscape_thumbnail
                                                            .as_ref()
                                                            .or(s.cropped_thumbnail.as_ref())
                                                            .or(s.thumbnail.as_ref())
                                                    } else {
                                                        s.cropped_thumbnail
                                                            .as_ref()
                                                            .or(s.thumbnail.as_ref())
                                                    }
                                                } else {
                                                    s.thumbnail.as_ref()
                                                };
                                                if let Some(tex) = active_tex {
                                                    let ts = tex.size_vec2();
                                                    let sc = (r.width() / ts.x.max(1.0))
                                                        .min(r.height() / ts.y.max(1.0));
                                                    let img_r = egui::Rect::from_center_size(
                                                        r.center(),
                                                        ts * sc,
                                                    );
                                                    ui.painter().image(
                                                        tex.id(),
                                                        img_r,
                                                        egui::Rect::from_min_max(
                                                            egui::pos2(0.0, 0.0),
                                                            egui::pos2(1.0, 1.0),
                                                        ),
                                                        egui::Color32::WHITE,
                                                    );
                                                    ui.painter().rect_stroke(
                                                        img_r,
                                                        2.0,
                                                        egui::Stroke::new(1.0_f32, ACCENT_BLUE),
                                                        egui::StrokeKind::Outside,
                                                    );
                                                    return;
                                                }
                                            }
                                            ui.painter().rect_filled(r, 5.0, ACCENT_BLUE_TINT);
                                            ui.painter().rect_stroke(
                                                r,
                                                5.0,
                                                egui::Stroke::new(
                                                    1.0_f32,
                                                    ACCENT_BLUE.gamma_multiply(0.55),
                                                ),
                                                egui::StrokeKind::Inside,
                                            );
                                            Self::paint_preset_side_illustration(
                                                ui.painter(),
                                                r.shrink(6.0),
                                                self.preset_kind,
                                                slot_num,
                                                ACCENT_BLUE,
                                            );
                                            ui.painter().text(
                                                egui::pos2(r.center().x, r.bottom() - 8.0),
                                                egui::Align2::CENTER_BOTTOM,
                                                tag,
                                                egui::FontId::proportional(9.5),
                                                ACCENT_BLUE,
                                            );
                                        };

                                    match self.preset_kind {
                                        PresetKind::IdCardTwoSide => {
                                            let w_frac = match self.preset_id_size {
                                                IdCardSize::Standard => 0.56_f32,
                                                IdCardSize::Large => 0.72_f32,
                                            };
                                            let cw = page_rect.width() * w_frac;
                                            let ch = cw * 0.63;
                                            let top_r = egui::Rect::from_min_size(
                                                egui::pos2(
                                                    page_rect.center().x - cw * 0.5,
                                                    page_rect.top() + page_rect.height() * 0.07,
                                                ),
                                                egui::vec2(cw, ch),
                                            );
                                            let mid_r = egui::Rect::from_min_size(
                                                egui::pos2(
                                                    page_rect.center().x - cw * 0.5,
                                                    top_r.bottom() + page_rect.height() * 0.06,
                                                ),
                                                egui::vec2(cw, ch),
                                            );
                                            draw_slot_preview(
                                                self.preset_side1.as_ref(),
                                                top_r,
                                                "SIDE 1 (TOP)",
                                                1,
                                            );
                                            draw_slot_preview(
                                                self.preset_side2.as_ref(),
                                                mid_r,
                                                "SIDE 2 (MIDDLE)",
                                                2,
                                            );
                                        }
                                        PresetKind::BigAadhaarColumns => {
                                            let mx = page_rect.width() * 0.06;
                                            let my = page_rect.height() * 0.06;
                                            let gap = page_rect.width() * 0.05;
                                            let cw = (page_rect.width() - 2.0 * mx - gap) * 0.5;
                                            let ch = page_rect.height() - 2.0 * my;
                                            let r1 = egui::Rect::from_min_size(
                                                egui::pos2(
                                                    page_rect.left() + mx,
                                                    page_rect.top() + my,
                                                ),
                                                egui::vec2(cw, ch),
                                            );
                                            let r2 = egui::Rect::from_min_size(
                                                egui::pos2(
                                                    page_rect.left() + mx + cw + gap,
                                                    page_rect.top() + my,
                                                ),
                                                egui::vec2(cw, ch),
                                            );
                                            draw_slot_preview(
                                                self.preset_side1.as_ref(),
                                                r1,
                                                "COLUMN 1",
                                                1,
                                            );
                                            draw_slot_preview(
                                                self.preset_side2.as_ref(),
                                                r2,
                                                "COLUMN 2",
                                                2,
                                            );
                                        }
                                    }
                                });
                                ui.add_space(6.0);
                            });
                        });
                    });
                }
            });
        });

        if let Some(slot_num) = rotate_slot {
            if slot_num == 1 {
                if let Some(s) = self.preset_side1.take() {
                    let next_rot = (s.rotation_steps + 1) % 4;
                    self.preset_side1 = Some(Self::make_preset_slot(
                        ctx,
                        "1",
                        s.image,
                        s.dpi,
                        next_rot,
                        s.source_label,
                    ));
                }
            } else if let Some(s) = self.preset_side2.take() {
                let next_rot = (s.rotation_steps + 1) % 4;
                self.preset_side2 = Some(Self::make_preset_slot(
                    ctx,
                    "2",
                    s.image,
                    s.dpi,
                    next_rot,
                    s.source_label,
                ));
            }
        }
        if let Some(slot_num) = clear_slot {
            if slot_num == 1 {
                self.preset_side1 = None;
            } else {
                self.preset_side2 = None;
            }
        }
        if let Some(target) = scan_slot {
            self.start_scan(ctx.clone(), target);
        }
        if let Some(target) = open_slot {
            self.open_preset_file_dialog(ctx.clone(), target);
        }
        if do_compose {
            self.start_preset_compose(ctx.clone());
        }
    }

    fn draw_secondary_view(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG_CANVAS)
                    .inner_margin(egui::Margin::symmetric(28, 22)),
            )
            .show(ctx, |ui| match self.active_view {
                RailView::Presets => {
                    self.draw_presets_view(ui, ctx);
                }
                RailView::Recent => {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("Recent Scans")
                                    .strong()
                                    .size(20.0)
                                    .color(TEXT_DARK),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Click any scan from this session to reopen or append it as a new page.",
                                )
                                .size(12.5)
                                .color(TEXT_MUTED),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Back to Workspace")
                                            .color(egui::Color32::WHITE)
                                            .strong(),
                                    )
                                    .fill(ACCENT_BLUE)
                                    .corner_radius(16.0)
                                    .min_size(egui::vec2(140.0, 32.0)),
                                )
                                .clicked()
                            {
                                self.active_view = RailView::Workspace;
                            }
                            if !self.recent_scans.is_empty()
                                && ui
                                    .add(
                                        egui::Button::new("Clear History")
                                            .corner_radius(16.0)
                                            .min_size(egui::vec2(110.0, 32.0)),
                                    )
                                    .clicked()
                            {
                                self.recent_scans.clear();
                            }
                        });
                    });

                    ui.add_space(16.0);

                    if self.recent_scans.is_empty() {
                        Self::card_frame().show(ui, |ui| {
                            ui.set_min_width(420.0);
                            ui.vertical_centered(|ui| {
                                ui.add_space(24.0);
                                ui.label(
                                    egui::RichText::new("No scans yet in this session")
                                        .strong()
                                        .size(15.0)
                                        .color(TEXT_DARK),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new(
                                        "Return to AnyPrint and scan a page to see it here.",
                                    )
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(24.0);
                            });
                        });
                    } else {
                        let card_w = 220.0_f32;
                        let cols = ((ui.available_width() + 14.0) / (card_w + 14.0))
                            .floor()
                            .max(1.0) as usize;
                        let mut picked: Option<(Arc<DynamicImage>, u32, ScanTarget)> = None;

                        egui::ScrollArea::vertical().show(ui, |ui| {
                            egui::Grid::new("recent_scans_grid")
                                .spacing([14.0, 14.0])
                                .show(ui, |ui| {
                                    for (idx, entry) in self.recent_scans.iter().enumerate() {
                                        Self::card_frame().show(ui, |ui| {
                                            ui.set_width(card_w - 24.0);
                                            ui.vertical(|ui| {
                                                // Centered thumbnail box of uniform height
                                                let thumb_box_h = 150.0_f32;
                                                let (box_rect, _) = ui.allocate_exact_size(
                                                    egui::vec2(ui.available_width(), thumb_box_h),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().rect_filled(
                                                    box_rect,
                                                    8.0,
                                                    BG_CANVAS,
                                                );
                                                let tex_size = entry.thumbnail.size_vec2();
                                                let scale = ((box_rect.width() - 16.0) / tex_size.x)
                                                    .min((box_rect.height() - 16.0) / tex_size.y)
                                                    .max(0.05);
                                                let img_size = tex_size * scale;
                                                let img_rect = egui::Rect::from_center_size(
                                                    box_rect.center(),
                                                    img_size,
                                                );
                                                ui.painter().rect_filled(
                                                    img_rect.expand(2.0),
                                                    2.0,
                                                    egui::Color32::WHITE,
                                                );
                                                ui.painter().image(
                                                    entry.thumbnail.id(),
                                                    img_rect,
                                                    egui::Rect::from_min_max(
                                                        egui::pos2(0.0, 0.0),
                                                        egui::pos2(1.0, 1.0),
                                                    ),
                                                    egui::Color32::WHITE,
                                                );

                                                ui.add_space(8.0);
                                                ui.label(
                                                    egui::RichText::new(&entry.label)
                                                        .strong()
                                                        .size(14.0)
                                                        .color(TEXT_DARK),
                                                );
                                                let dims = format!(
                                                    "{} × {} px  •  {} DPI",
                                                    entry.image.width(),
                                                    entry.image.height(),
                                                    entry.dpi
                                                );
                                                ui.label(
                                                    egui::RichText::new(dims)
                                                        .size(12.0)
                                                        .color(TEXT_MUTED),
                                                );
                                                ui.add_space(8.0);

                                                if Self::pill_action_button(
                                                    ui,
                                                    true,
                                                    "Open as Page",
                                                    PillStyle {
                                                        fill: ACCENT_BLUE,
                                                        text_color: egui::Color32::WHITE,
                                                        stroke: egui::Stroke::NONE,
                                                        height: 30.0,
                                                    },
                                                    None,
                                                ) {
                                                    picked = Some((
                                                        Arc::clone(&entry.image),
                                                        entry.dpi,
                                                        ScanTarget::ReplaceDocument,
                                                    ));
                                                }
                                                if !self.pages.is_empty() {
                                                    ui.add_space(5.0);
                                                    if Self::pill_action_button(
                                                        ui,
                                                        true,
                                                        "+ Append as Page",
                                                        PillStyle {
                                                            fill: ACCENT_BLUE_TINT,
                                                            text_color: ACCENT_BLUE,
                                                            stroke: egui::Stroke::new(
                                                                1.0_f32,
                                                                ACCENT_BLUE.gamma_multiply(0.35),
                                                            ),
                                                            height: 28.0,
                                                        },
                                                        None,
                                                    ) {
                                                        picked = Some((
                                                            Arc::clone(&entry.image),
                                                            entry.dpi,
                                                            ScanTarget::AppendPage,
                                                        ));
                                                    }
                                                }
                                            });
                                        });

                                        if (idx + 1) % cols == 0 {
                                            ui.end_row();
                                        }
                                    }
                                });
                        });

                        if let Some((img, dpi, target)) = picked {
                            let new_page = self.build_scanned_page(img, dpi);
                            match target {
                                ScanTarget::ReplaceDocument => {
                                    self.pages.clear();
                                    self.pages.push(new_page);
                                    self.current_page = 0;
                                }
                                ScanTarget::AppendPage => {
                                    self.pages.push(new_page);
                                    self.current_page = self.pages.len() - 1;
                                }
                                ScanTarget::PresetSlot1 | ScanTarget::PresetSlot2 => {}
                            }
                            self.active_view = RailView::Workspace;
                            self.queue_preview_update(self.current_page);
                        }
                    }
                }
                RailView::Settings => {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("Default Preferences")
                                    .strong()
                                    .size(20.0)
                                    .color(TEXT_DARK),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Customize startup scan quality, document enhancement, and printing defaults.",
                                )
                                .size(12.5)
                                .color(TEXT_MUTED),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Done")
                                            .color(egui::Color32::WHITE)
                                            .strong(),
                                    )
                                    .fill(ACCENT_BLUE)
                                    .corner_radius(16.0)
                                    .min_size(egui::vec2(96.0, 32.0)),
                                )
                                .clicked()
                            {
                                self.active_view = RailView::Workspace;
                            }
                        });
                    });

                    ui.add_space(16.0);

                    egui::ScrollArea::vertical().show(ui, |ui| {
                        let max_w = 720.0_f32.min(ui.available_width());
                        ui.set_max_width(max_w);

                        // Card 1: Scan & Enhancement Defaults
                        Self::card_frame().show(ui, |ui| {
                            ui.label(
                                egui::RichText::new("Scan & Enhancement Defaults")
                                    .strong()
                                    .size(15.0)
                                    .color(TEXT_DARK),
                            );
                            ui.add_space(10.0);

                            let label_w = 140.0_f32;
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [label_w, 30.0],
                                    egui::Label::new(
                                        egui::RichText::new("Default Resolution").color(TEXT_MUTED),
                                    ),
                                );
                                let btn_w = ((ui.available_width() - 12.0) / 3.0).max(70.0);
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for (dpi, label) in [
                                    (ScanDpi::Dpi150, "150 DPI"),
                                    (ScanDpi::Dpi300, "300 DPI"),
                                    (ScanDpi::Dpi600, "600 DPI"),
                                ] {
                                    if Self::pill_toggle(
                                        ui,
                                        self.settings.scan_dpi == dpi,
                                        label,
                                        btn_w,
                                    ) {
                                        self.settings.scan_dpi = dpi;
                                        self.settings.save();
                                    }
                                }
                            });

                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [label_w, 30.0],
                                    egui::Label::new(
                                        egui::RichText::new("Default Scan Mode").color(TEXT_MUTED),
                                    ),
                                );
                                let btn_w = ((ui.available_width() - 6.0) / 2.0).max(90.0);
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for mode in [ScanColorMode::Color, ScanColorMode::Grayscale] {
                                    if Self::pill_toggle(
                                        ui,
                                        self.settings.scan_color == mode,
                                        mode.label(),
                                        btn_w,
                                    ) {
                                        self.settings.scan_color = mode;
                                        self.settings.save();
                                    }
                                }
                            });

                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [label_w, 30.0],
                                    egui::Label::new(
                                        egui::RichText::new("Auto-Enhance Filter").color(TEXT_MUTED),
                                    ),
                                );
                                let btn_w = ((ui.available_width() - 12.0) / 3.0).max(70.0);
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for preset in [
                                    DocumentPreset::BankPassbook,
                                    DocumentPreset::NormalDoc,
                                    DocumentPreset::None,
                                ] {
                                    if Self::pill_toggle(
                                        ui,
                                        self.settings.document_preset == preset,
                                        preset.label(),
                                        btn_w,
                                    ) {
                                        self.settings.document_preset = preset;
                                        self.settings.save();
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(
                                    "Bank Passbook boosts faint dot-matrix text & rotates 90 deg CW; Normal Doc applies gentle detailing for regular documents.",
                                )
                                .size(12.0)
                                .color(TEXT_MUTED),
                            );
                        });

                        ui.add_space(12.0);

                        // Card 2: Print Defaults
                        Self::card_frame().show(ui, |ui| {
                            ui.label(
                                egui::RichText::new("Print & Paper Defaults")
                                    .strong()
                                    .size(15.0)
                                    .color(TEXT_DARK),
                            );
                            ui.add_space(10.0);

                            let label_w = 140.0_f32;
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [label_w, 30.0],
                                    egui::Label::new(
                                        egui::RichText::new("Paper Size").color(TEXT_MUTED),
                                    ),
                                );
                                let btn_w = ((ui.available_width() - 6.0) / 2.0).max(90.0);
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for paper in [PaperSize::A4, PaperSize::Letter] {
                                    if Self::pill_toggle(
                                        ui,
                                        self.settings.paper_size == paper,
                                        paper.label(),
                                        btn_w,
                                    ) {
                                        self.settings.paper_size = paper;
                                        self.settings.save();
                                    }
                                }
                            });

                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [label_w, 30.0],
                                    egui::Label::new(
                                        egui::RichText::new("Print Quality").color(TEXT_MUTED),
                                    ),
                                );
                                let btn_w = ((ui.available_width() - 12.0) / 3.0).max(70.0);
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for q in
                                    [PrintQuality::Draft, PrintQuality::Normal, PrintQuality::High]
                                {
                                    if Self::pill_toggle(
                                        ui,
                                        self.settings.print_quality == q,
                                        q.label(),
                                        btn_w,
                                    ) {
                                        self.settings.print_quality = q;
                                        self.settings.save();
                                    }
                                }
                            });

                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [label_w, 30.0],
                                    egui::Label::new(
                                        egui::RichText::new("Page Scaling").color(TEXT_MUTED),
                                    ),
                                );
                                let btn_w = ((ui.available_width() - 6.0) / 2.0).max(90.0);
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for s in [PrintScaling::FitToPage, PrintScaling::ActualSize] {
                                    if Self::pill_toggle(
                                        ui,
                                        self.settings.print_scaling == s,
                                        s.label(),
                                        btn_w,
                                    ) {
                                        self.settings.print_scaling = s;
                                        self.settings.save();
                                    }
                                }
                            });
                        });

                        ui.add_space(12.0);

                        // Card 3: App Updates (GitHub Releases)
                        Self::card_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("App Updates")
                                        .strong()
                                        .size(15.0)
                                        .color(TEXT_DARK),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Current: v{CURRENT_VERSION}"
                                            ))
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                        );
                                    },
                                );
                            });
                            ui.add_space(6.0);

                            if ui
                                .checkbox(
                                    &mut self.settings.auto_check_updates,
                                    "Automatically check GitHub for updates on startup",
                                )
                                .changed()
                            {
                                self.settings.save();
                            }

                            ui.add_space(8.0);
                            let busy_updating = matches!(
                                self.update_state,
                                UpdateState::Checking | UpdateState::Downloading(_)
                            );
                            let mut trigger_check = false;
                            let mut trigger_install: Option<ReleaseInfo> = None;

                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        !busy_updating,
                                        egui::Button::new("Check for Updates")
                                            .corner_radius(16.0)
                                            .min_size(egui::vec2(145.0, 32.0)),
                                    )
                                    .clicked()
                                {
                                    trigger_check = true;
                                }

                                match &self.update_state {
                                    UpdateState::Idle => {
                                        ui.label(
                                            egui::RichText::new(
                                                "Checks GitHub Releases for newer builds.",
                                            )
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                        );
                                    }
                                    UpdateState::Checking => {
                                        ui.spinner();
                                        ui.label(
                                            egui::RichText::new("Checking GitHub for updates...")
                                                .size(12.5)
                                                .color(TEXT_MUTED),
                                        );
                                    }
                                    UpdateState::UpToDate { current_version } => {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Up to date (v{current_version} is the latest)."
                                            ))
                                            .size(12.5)
                                            .strong()
                                            .color(ACCENT_GREEN),
                                        );
                                    }
                                    UpdateState::Available(rel) => {
                                        let install_btn = egui::Button::new(
                                            egui::RichText::new(format!(
                                                "Update to {}",
                                                rel.tag_name
                                            ))
                                            .color(egui::Color32::WHITE)
                                            .strong(),
                                        )
                                        .fill(ACCENT_GREEN)
                                        .corner_radius(16.0)
                                        .min_size(egui::vec2(150.0, 32.0));
                                        if ui.add(install_btn).clicked() {
                                            trigger_install = Some(rel.clone());
                                        }
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "New release {} ready!",
                                                rel.tag_name
                                            ))
                                            .size(12.5)
                                            .strong()
                                            .color(ACCENT_BLUE),
                                        );
                                    }
                                    UpdateState::Downloading(ver) => {
                                        ui.spinner();
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Downloading {ver} and restarting..."
                                            ))
                                            .size(12.5)
                                            .strong()
                                            .color(ACCENT_BLUE),
                                        );
                                    }
                                    UpdateState::Error(msg) => {
                                        ui.label(
                                            egui::RichText::new(msg)
                                                .size(12.0)
                                                .color(egui::Color32::from_rgb(185, 45, 45)),
                                        );
                                    }
                                }
                            });

                            if let UpdateState::Available(rel) = &self.update_state {
                                if !rel.notes.is_empty() {
                                    ui.add_space(6.0);
                                    let summary: String =
                                        rel.notes.chars().take(240).collect();
                                    ui.label(
                                        egui::RichText::new(summary)
                                            .size(11.5)
                                            .color(TEXT_MUTED),
                                    );
                                }
                            }

                            if trigger_check {
                                self.start_update_check(ctx.clone(), false);
                            }
                            if let Some(rel) = trigger_install {
                                self.start_update_install(ctx.clone(), rel);
                            }
                        });

                        ui.add_space(12.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new("Reset All Defaults")
                                        .corner_radius(16.0)
                                        .min_size(egui::vec2(140.0, 34.0)),
                                )
                                .clicked()
                            {
                                self.settings = AppSettings::default();
                                self.settings.save();
                                self.status_message = "Restored default preferences.".to_owned();
                            }
                        });
                    });
                }
                RailView::Help => {
                    ui.horizontal(|ui| {
                        if let Some(logo) = &self.app_logo {
                            ui.image((logo.id(), egui::vec2(44.0, 44.0)));
                            ui.add_space(8.0);
                        }
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("AnyPrint — Quick Guide")
                                    .strong()
                                    .size(20.0)
                                    .color(TEXT_DARK),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Simple photocopy & document utility for Canon USB printers",
                                )
                                .size(12.5)
                                .color(TEXT_MUTED),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Back to Workspace")
                                            .color(egui::Color32::WHITE)
                                            .strong(),
                                    )
                                    .fill(ACCENT_BLUE)
                                    .corner_radius(16.0)
                                    .min_size(egui::vec2(140.0, 32.0)),
                                )
                                .clicked()
                            {
                                self.active_view = RailView::Workspace;
                            }
                        });
                    });
                    ui.add_space(14.0);
                    Self::card_frame().show(ui, |ui| {
                        ui.set_max_width(620.0);
                        ui.label(
                            egui::RichText::new("How to scan and print multiple pages")
                                .strong()
                                .size(15.0)
                                .color(TEXT_DARK),
                        );
                        ui.add_space(8.0);
                        ui.label("1. Place Page 1 face-down on the Canon scanner glass and click \"Scan Page\".");
                        ui.label("2. Swap or flip to Page 2 and click \"+ Add Page (Scan Next)\".");
                        ui.label("3. Use the < and > arrows on the left/right of the preview to switch pages.");
                        ui.label("4. Click \"Print\" (or \"Print Pages...\") to print in Grayscale or Colour, or \"Save as PDF / PNG\".");
                        ui.label("5. Click the + button above Home on the left bar whenever you want to start a fresh document.");
                        ui.add_space(12.0);
                        ui.label(
                            egui::RichText::new("Canon G2010 Passbook Tip")
                                .strong()
                                .size(15.0)
                                .color(TEXT_DARK),
                        );
                        ui.add_space(4.0);
                        ui.label("For passbooks with blue stamps and passport photos, click \"Use Colour + 300 DPI (Best for Stamps)\" before scanning, then leave Colour Type on Grayscale (B&W) when printing to save ink.");
                    });
                }
                RailView::Workspace => {}
            });
    }

    fn draw_status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status_bar")
            .frame(
                egui::Frame::new()
                    .fill(BG_CARD)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(egui::Margin::symmetric(14, 6)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.is_hardware_busy() || self.processing_preview {
                        ui.spinner();
                    }
                    ui.label(egui::RichText::new(&self.status_message).size(12.0));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut zoom_val = self.zoom_factor.unwrap_or(1.0);
                        ui.label(
                            egui::RichText::new(format!("{}%", (zoom_val * 100.0).round() as i32))
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                        ui.spacing_mut().slider_width = 95.0;
                        if ui
                            .add(egui::Slider::new(&mut zoom_val, 0.25..=3.0).show_value(false))
                            .changed()
                        {
                            self.zoom_factor = Some(zoom_val);
                        }
                        ui.label(egui::RichText::new("Zoom:").size(12.0).color(TEXT_MUTED));
                        ui.separator();
                        let page_label = if self.pages.is_empty() {
                            "Page 1 of 1".to_owned()
                        } else {
                            format!("Page {} of {}", self.current_page + 1, self.pages.len())
                        };
                        ui.label(egui::RichText::new(page_label).size(12.0).color(TEXT_MUTED));
                        ui.separator();
                        if self.scanning {
                            ui.add(
                                egui::ProgressBar::new(self.scan_progress)
                                    .desired_width(130.0)
                                    .show_percentage(),
                            );
                        } else if self.printing {
                            ui.add(
                                egui::ProgressBar::new(self.print_progress)
                                    .desired_width(130.0)
                                    .show_percentage(),
                            );
                        } else if self.importing {
                            ui.add(
                                egui::ProgressBar::new(self.import_progress)
                                    .desired_width(130.0)
                                    .show_percentage(),
                            );
                        } else {
                            ui.label(egui::RichText::new("Idle").size(12.0).color(TEXT_MUTED));
                        }
                    });
                });
            });
    }
    fn handle_drag_and_drop(&mut self, ctx: &egui::Context) {
        let (is_hovering, dropped) =
            ctx.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.clone()));

        if is_hovering && !self.is_hardware_busy() {
            egui::Area::new(egui::Id::new("drag_drop_overlay"))
                .fixed_pos(egui::pos2(0.0, 0.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    let screen = ctx.screen_rect();
                    ui.painter().rect_filled(
                        screen,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(22, 114, 230, 35),
                    );
                    let box_rect = screen.shrink(28.0);
                    ui.painter().rect_stroke(
                        box_rect,
                        18.0,
                        egui::Stroke::new(3.0_f32, ACCENT_BLUE),
                        egui::StrokeKind::Inside,
                    );
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(box_rect), |ui| {
                        ui.centered_and_justified(|ui| {
                            egui::Frame::new()
                                .fill(BG_CARD)
                                .stroke(egui::Stroke::new(1.5_f32, ACCENT_BLUE))
                                .corner_radius(16.0)
                                .inner_margin(egui::Margin::symmetric(24, 16))
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(
                                            "Drop PDF or Image to open in AnyPrint",
                                        )
                                        .strong()
                                        .size(18.0)
                                        .color(ACCENT_BLUE),
                                    );
                                });
                        });
                    });
                });
        }

        if !dropped.is_empty() && !self.is_hardware_busy() {
            let paths: Vec<std::path::PathBuf> = dropped
                .into_iter()
                .filter_map(|f| f.path)
                .filter(|p| is_supported_import_file(p))
                .collect();

            if paths.is_empty() {
                self.error_banner = Some(
                    "Unsupported file dropped. Please drop a PDF, PNG, JPG, BMP, or TIFF file."
                        .to_owned(),
                );
                self.status_message = "Unsupported file type.".to_owned();
            } else if self.pages.is_empty() {
                self.start_import(ctx.clone(), paths, ScanTarget::ReplaceDocument);
            } else {
                self.pending_drop_paths = Some(paths);
            }
        }
    }
}

impl eframe::App for AnyPrintApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events(ctx);
        self.handle_drag_and_drop(ctx);
        self.draw_menu_bar(ctx);
        self.draw_status_bar(ctx);
        self.draw_left_rail(ctx);

        if self.active_view == RailView::Workspace {
            egui::SidePanel::right("controls_panel")
                .resizable(false)
                .exact_width(392.0)
                .frame(
                    egui::Frame::new()
                        .fill(BG_CANVAS)
                        .inner_margin(egui::Margin::symmetric(12, 10)),
                )
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if let Some(err) = &self.error_banner {
                                egui::Frame::new()
                                    .fill(egui::Color32::from_rgb(255, 235, 235))
                                    .stroke(egui::Stroke::new(
                                        1.0_f32,
                                        egui::Color32::from_rgb(200, 60, 60),
                                    ))
                                    .corner_radius(10.0)
                                    .inner_margin(10.0)
                                    .show(ui, |ui| {
                                        ui.colored_label(egui::Color32::from_rgb(160, 20, 20), err);
                                    });
                                ui.add_space(8.0);
                            }

                            self.draw_devices_card(ui, ctx);
                            ui.add_space(4.0);
                            self.draw_scan_card(ui, ctx);
                            ui.add_space(4.0);
                            self.draw_adjust_card(ui);
                            ui.add_space(4.0);
                            self.draw_print_card(ui, ctx);
                            ui.add_space(2.0);
                        });
                });

            self.draw_preview_panel(ctx);
        } else {
            self.draw_secondary_view(ctx);
        }

        self.draw_popups(ctx);
    }
}
