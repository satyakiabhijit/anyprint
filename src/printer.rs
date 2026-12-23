use crate::error::AppError;
use crate::settings::{PaperSize, PrintColorMode, PrintQuality, PrintScaling};
use image::DynamicImage;
use std::ffi::c_void;
use std::mem::size_of;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, GetDeviceCaps, ResetDCW, SetBrushOrgEx, SetStretchBltMode, StretchDIBits,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DEVMODEW, DIB_RGB_COLORS, DMCOLOR_COLOR,
    DMCOLOR_MONOCHROME, DMORIENT_LANDSCAPE, DMORIENT_PORTRAIT, DMPAPER_A4, DMPAPER_LETTER,
    DMRES_DRAFT, DMRES_HIGH, DMRES_MEDIUM, DM_COLOR, DM_COPIES, DM_IN_BUFFER, DM_ORIENTATION,
    DM_OUT_BUFFER, DM_PAPERSIZE, DM_PRINTQUALITY, HALFTONE, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY,
    SRCCOPY, VERTRES,
};
use windows::Win32::Graphics::Printing::{
    ClosePrinter, DocumentPropertiesW, EnumPrintersW, GetPrinterW, OpenPrinterW,
    PRINTER_ATTRIBUTE_WORK_OFFLINE, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_HANDLE,
    PRINTER_INFO_2W, PRINTER_STATUS_DOOR_OPEN, PRINTER_STATUS_ERROR, PRINTER_STATUS_OFFLINE,
    PRINTER_STATUS_PAPER_JAM, PRINTER_STATUS_PAPER_OUT,
};
use windows::Win32::Storage::Xps::{EndDoc, EndPage, StartDocW, StartPage, DOCINFOW};

/// Information about an installed Windows printer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrinterDevice {
    pub name: String,
    pub driver_name: String,
    pub port_name: String,
    pub is_offline: bool,
    pub is_paper_out: bool,
}

impl PrinterDevice {
    /// Returns true if this looks like a Canon printer.
    pub fn is_canon(&self) -> bool {
        self.name.to_ascii_lowercase().contains("canon")
            || self.driver_name.to_ascii_lowercase().contains("canon")
    }

    /// Short human-readable status string.
    pub fn status_label(&self) -> &'static str {
        if self.is_paper_out {
            "Out of paper"
        } else if self.is_offline {
            "Offline"
        } else {
            "Ready"
        }
    }
}

/// Parameters for a GDI print job.
#[derive(Debug, Clone)]
pub struct PrintJobRequest {
    pub printer_name: String,
    pub copies: u16,
    pub paper_size: PaperSize,
    pub color_mode: PrintColorMode,
    pub quality: PrintQuality,
    pub scaling: PrintScaling,
}

struct PrinterHandleGuard(PRINTER_HANDLE);

impl Drop for PrinterHandleGuard {
    fn drop(&mut self) {
        // SAFETY: Handle was opened via OpenPrinterW.
        unsafe {
            let _ = ClosePrinter(self.0);
        }
    }
}

struct DcGuard(HDC);

impl Drop for DcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: HDC was created via CreateDCW.
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

/// Enumerates local and connected Windows printers using the Print Spooler API.
pub fn list_printers() -> Result<Vec<PrinterDevice>, AppError> {
    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    let mut bytes_needed: u32 = 0;
    let mut returned: u32 = 0;

    // SAFETY: First call queries required buffer size with None buffer.
    let first_ok = unsafe {
        EnumPrintersW(
            flags,
            PCWSTR::null(),
            2,
            None,
            &mut bytes_needed,
            &mut returned,
        )
    };

    if first_ok.is_ok() && bytes_needed == 0 {
        return Ok(Vec::new());
    }

    if let Err(err) = first_ok {
        if err.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() {
            return Err(AppError::Print(format!("Failed to query printers: {err}")));
        }
    }

    if bytes_needed == 0 {
        return Ok(Vec::new());
    }

    let mut buffer = vec![0u8; bytes_needed as usize];

    // SAFETY: Buffer is sized to `bytes_needed` bytes as reported by EnumPrintersW.
    unsafe {
        EnumPrintersW(
            flags,
            PCWSTR::null(),
            2,
            Some(buffer.as_mut_slice()),
            &mut bytes_needed,
            &mut returned,
        )
    }
    .map_err(|e| AppError::Print(format!("Failed to list printers: {e}")))?;

    let mut printers = Vec::with_capacity(returned as usize);
    let info_size = size_of::<PRINTER_INFO_2W>();

    for i in 0..(returned as usize) {
        let offset = i * info_size;
        if offset + info_size > buffer.len() {
            break;
        }
        // SAFETY: Read unaligned PRINTER_INFO_2W from buffer returned by EnumPrintersW.
        let info = unsafe {
            std::ptr::read_unaligned(buffer.as_ptr().add(offset) as *const PRINTER_INFO_2W)
        };

        let name = pwstr_to_string(info.pPrinterName);
        if name.is_empty() {
            continue;
        }
        let driver_name = pwstr_to_string(info.pDriverName);
        let port_name = pwstr_to_string(info.pPortName);

        let is_offline = (info.Attributes & PRINTER_ATTRIBUTE_WORK_OFFLINE) != 0
            || (info.Status & PRINTER_STATUS_OFFLINE) != 0;
        let is_paper_out = (info.Status & PRINTER_STATUS_PAPER_OUT) != 0;

        printers.push(PrinterDevice {
            name,
            driver_name,
            port_name,
            is_offline,
            is_paper_out,
        });
    }

    // Sort Canon printers first, then alphabetically.
    printers.sort_by(|a, b| {
        b.is_canon()
            .cmp(&a.is_canon())
            .then_with(|| a.name.cmp(&b.name))
    });

    Ok(printers)
}

/// Picks the best default printer index (saved name first, then Canon, then first available).
pub fn pick_default_printer_index(
    printers: &[PrinterDevice],
    saved_name: Option<&str>,
) -> Option<usize> {
    if printers.is_empty() {
        return None;
    }
    if let Some(name) = saved_name {
        if let Some(idx) = printers.iter().position(|p| p.name == name) {
            return Some(idx);
        }
    }
    printers
        .iter()
        .position(PrinterDevice::is_canon)
        .or(Some(0))
}

/// Prints one or more `(DynamicImage, source_dpi)` pages through the installed Windows printer driver via GDI.
pub fn print_pages<F>(
    pages: &[(DynamicImage, u32)],
    req: &PrintJobRequest,
    mut on_progress: F,
) -> Result<(), AppError>
where
    F: FnMut(f32, &str),
{
    if pages.is_empty() {
        return Err(AppError::Print("No pages to print.".to_owned()));
    }

    on_progress(0.08, "Checking printer status...");

    let wide_printer = to_wide_null(&req.printer_name);
    let mut hprinter = PRINTER_HANDLE::default();

    // SAFETY: OpenPrinterW opens a handle to the named Windows printer.
    unsafe { OpenPrinterW(PCWSTR(wide_printer.as_ptr()), &mut hprinter, None) }.map_err(|e| {
        AppError::Print(format!(
            "Could not open printer '{}': {e}",
            req.printer_name
        ))
    })?;

    let _printer_guard = PrinterHandleGuard(hprinter);
    check_printer_ready(hprinter)?;

    on_progress(0.18, "Configuring print settings...");

    let first_landscape = pages[0].0.width() > pages[0].0.height();
    let mut devmode_buf = build_configured_devmode(hprinter, &wide_printer, req, first_landscape)?;
    let devmode_ptr = devmode_buf.as_mut_ptr() as *const DEVMODEW;

    // SAFETY: CreateDCW creates a printer device context using the driver-configured DEVMODEW.
    let hdc = unsafe {
        CreateDCW(
            w!("WINSPOOL"),
            PCWSTR(wide_printer.as_ptr()),
            PCWSTR::null(),
            Some(devmode_ptr),
        )
    };
    if hdc.is_invalid() {
        return Err(AppError::Print(
            "Failed to create printer device context. Check that the Canon driver is installed."
                .to_owned(),
        ));
    }
    let _dc_guard = DcGuard(hdc);

    let doc_name = to_wide_null("Scan & Print Document");
    let doc_info = DOCINFOW {
        cbSize: size_of::<DOCINFOW>() as i32,
        lpszDocName: PCWSTR(doc_name.as_ptr()),
        lpszOutput: PCWSTR::null(),
        lpszDatatype: PCWSTR::null(),
        fwType: 0,
    };

    // SAFETY: StartDocW begins a single spooler job for all pages.
    let job_id = unsafe { StartDocW(hdc, &doc_info) };
    if job_id <= 0 {
        return Err(AppError::Print(
            "Printer refused to start the print job. Check that the printer is on and connected."
                .to_owned(),
        ));
    }

    let total_pages = pages.len();
    for (idx, (image, source_dpi)) in pages.iter().enumerate() {
        let pct_base = 0.22 + (idx as f32 / total_pages as f32) * 0.72;
        on_progress(
            pct_base,
            &format!("Sending page {} of {} to printer...", idx + 1, total_pages),
        );

        let is_landscape = image.width() > image.height();
        if idx > 0 {
            devmode_buf = build_configured_devmode(hprinter, &wide_printer, req, is_landscape)?;
            // SAFETY: ResetDCW updates page orientation before StartPage.
            unsafe {
                let _ = ResetDCW(hdc, devmode_buf.as_ptr() as *const DEVMODEW);
            }
        }

        // SAFETY: Query printable dimensions and DPI for the current page orientation.
        let (page_w, page_h, dpi_x, dpi_y) = unsafe {
            (
                GetDeviceCaps(Some(hdc), HORZRES),
                GetDeviceCaps(Some(hdc), VERTRES),
                GetDeviceCaps(Some(hdc), LOGPIXELSX).max(72),
                GetDeviceCaps(Some(hdc), LOGPIXELSY).max(72),
            )
        };

        if page_w <= 0 || page_h <= 0 {
            unsafe {
                EndDoc(hdc);
            }
            return Err(AppError::Print(
                "Printer reported invalid page dimensions.".to_owned(),
            ));
        }

        let (img_w, img_h) = (image.width(), image.height());
        let (dst_x, dst_y, dst_w, dst_h) = compute_print_rect(
            img_w,
            img_h,
            page_w,
            page_h,
            dpi_x,
            dpi_y,
            (*source_dpi).max(72),
            req.scaling,
        );

        let (dib_bytes, bmi) = build_bgr24_dib(image);

        // SAFETY: StartPage begins a single page on the active print job.
        if unsafe { StartPage(hdc) } <= 0 {
            unsafe {
                EndDoc(hdc);
            }
            return Err(AppError::Print(format!(
                "Failed to start page {}.",
                idx + 1
            )));
        }

        // SAFETY: HALFTONE provides high-quality scaling for photos and text.
        unsafe {
            let _ = SetStretchBltMode(hdc, HALFTONE);
            let _ = SetBrushOrgEx(hdc, 0, 0, None);
        }

        // SAFETY: `dib_bytes` contains `img_w * img_h` top-down 24-bit BGR pixels matching `bmi`.
        let scanlines = unsafe {
            StretchDIBits(
                hdc,
                dst_x,
                dst_y,
                dst_w,
                dst_h,
                0,
                0,
                img_w as i32,
                img_h as i32,
                Some(dib_bytes.as_ptr() as *const c_void),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            )
        };

        if scanlines == 0 {
            unsafe {
                EndPage(hdc);
                EndDoc(hdc);
            }
            return Err(AppError::Print(format!(
                "Failed to transfer page {} to the printer.",
                idx + 1
            )));
        }

        // SAFETY: EndPage finishes the current page.
        if unsafe { EndPage(hdc) } <= 0 {
            unsafe {
                EndDoc(hdc);
            }
            return Err(AppError::Print(format!(
                "Failed to finish page {}.",
                idx + 1
            )));
        }
    }

    on_progress(0.96, "Finishing print job...");

    // SAFETY: EndDoc submits the complete multi-page job to the Canon driver.
    if unsafe { EndDoc(hdc) } <= 0 {
        return Err(AppError::Print("Failed to submit print job.".to_owned()));
    }

    on_progress(1.0, "Sent to printer.");
    Ok(())
}

fn check_printer_ready(hprinter: PRINTER_HANDLE) -> Result<(), AppError> {
    let mut bytes_needed: u32 = 0;
    // SAFETY: First call queries required PRINTER_INFO_2W size.
    let _ = unsafe { GetPrinterW(hprinter, 2, None, &mut bytes_needed) };
    if bytes_needed == 0 {
        return Ok(());
    }

    let mut buf = vec![0u8; bytes_needed as usize];
    // SAFETY: Buffer is sized to `bytes_needed`.
    if unsafe { GetPrinterW(hprinter, 2, Some(buf.as_mut_slice()), &mut bytes_needed) }.is_err() {
        return Ok(());
    }

    if buf.len() < size_of::<PRINTER_INFO_2W>() {
        return Ok(());
    }

    // SAFETY: Read PRINTER_INFO_2W header from valid buffer.
    let info = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const PRINTER_INFO_2W) };

    if (info.Status & PRINTER_STATUS_PAPER_OUT) != 0 {
        return Err(AppError::OutOfPaper);
    }
    if (info.Status & PRINTER_STATUS_PAPER_JAM) != 0 {
        return Err(AppError::Print(
            "Paper jam detected in the printer. Clear the paper path and try again.".to_owned(),
        ));
    }
    if (info.Status & PRINTER_STATUS_DOOR_OPEN) != 0 {
        return Err(AppError::Print(
            "Printer cover is open. Close the cover and try again.".to_owned(),
        ));
    }
    if (info.Attributes & PRINTER_ATTRIBUTE_WORK_OFFLINE) != 0
        || (info.Status & PRINTER_STATUS_OFFLINE) != 0
    {
        return Err(AppError::PrinterOffline);
    }
    if (info.Status & PRINTER_STATUS_ERROR) != 0 {
        return Err(AppError::Print(
            "Printer reported an error state. Check the printer indicator lights.".to_owned(),
        ));
    }

    Ok(())
}

fn build_configured_devmode(
    hprinter: PRINTER_HANDLE,
    wide_printer: &[u16],
    req: &PrintJobRequest,
    landscape: bool,
) -> Result<Vec<u8>, AppError> {
    // SAFETY: Query total DEVMODEW size including driver-private extra bytes.
    let size = unsafe {
        DocumentPropertiesW(None, hprinter, PCWSTR(wide_printer.as_ptr()), None, None, 0)
    };

    if size <= 0 || (size as usize) < size_of::<DEVMODEW>() {
        return Err(AppError::Print(
            "Failed to query printer settings from the Canon driver.".to_owned(),
        ));
    }

    let mut buf = vec![0u8; size as usize];
    let dm_ptr = buf.as_mut_ptr() as *mut DEVMODEW;

    // SAFETY: Populate default DEVMODEW from driver.
    let res_out = unsafe {
        DocumentPropertiesW(
            None,
            hprinter,
            PCWSTR(wide_printer.as_ptr()),
            Some(dm_ptr),
            None,
            DM_OUT_BUFFER.0,
        )
    };
    if res_out < 0 {
        return Err(AppError::Print(
            "Failed to read default printer settings.".to_owned(),
        ));
    }

    // SAFETY: `dm_ptr` points to a valid DEVMODEW buffer of `size` bytes.
    unsafe {
        let dm = &mut *dm_ptr;
        dm.dmFields |= DM_ORIENTATION | DM_PAPERSIZE | DM_COPIES | DM_COLOR | DM_PRINTQUALITY;
        dm.Anonymous1.Anonymous1.dmOrientation = if landscape {
            DMORIENT_LANDSCAPE as i16
        } else {
            DMORIENT_PORTRAIT as i16
        };
        dm.Anonymous1.Anonymous1.dmPaperSize = match req.paper_size {
            PaperSize::A4 => DMPAPER_A4 as i16,
            PaperSize::Letter => DMPAPER_LETTER as i16,
        };
        dm.Anonymous1.Anonymous1.dmCopies = req.copies.clamp(1, 99) as i16;
        dm.dmColor = match req.color_mode {
            PrintColorMode::Color => DMCOLOR_COLOR,
            PrintColorMode::BlackAndWhite => DMCOLOR_MONOCHROME,
        };
        dm.Anonymous1.Anonymous1.dmPrintQuality = match req.quality {
            PrintQuality::Draft => DMRES_DRAFT as i16,
            PrintQuality::Normal => DMRES_MEDIUM as i16,
            PrintQuality::High => DMRES_HIGH as i16,
        };

        // Let the Canon driver validate and merge the modified fields into its private section.
        let _ = DocumentPropertiesW(
            None,
            hprinter,
            PCWSTR(wide_printer.as_ptr()),
            Some(dm_ptr),
            Some(dm_ptr),
            (DM_IN_BUFFER | DM_OUT_BUFFER).0,
        );
    }

    Ok(buf)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_print_rect(
    img_w: u32,
    img_h: u32,
    page_w: i32,
    page_h: i32,
    printer_dpi_x: i32,
    printer_dpi_y: i32,
    source_dpi: u32,
    scaling: PrintScaling,
) -> (i32, i32, i32, i32) {
    let (dst_w, dst_h) = match scaling {
        PrintScaling::FitToPage => {
            let sx = page_w as f64 / img_w.max(1) as f64;
            let sy = page_h as f64 / img_h.max(1) as f64;
            let scale = sx.min(sy);
            (
                (img_w as f64 * scale).round() as i32,
                (img_h as f64 * scale).round() as i32,
            )
        }
        PrintScaling::ActualSize => {
            let sdpi = source_dpi.max(72) as f64;
            (
                (img_w as f64 * printer_dpi_x as f64 / sdpi).round() as i32,
                (img_h as f64 * printer_dpi_y as f64 / sdpi).round() as i32,
            )
        }
    };

    let dst_w = dst_w.max(1);
    let dst_h = dst_h.max(1);
    let dst_x = (page_w - dst_w) / 2;
    let dst_y = (page_h - dst_h) / 2;
    (dst_x, dst_y, dst_w, dst_h)
}

pub(crate) fn build_bgr24_dib(image: &DynamicImage) -> (Vec<u8>, BITMAPINFO) {
    let rgb = image.to_rgb8();
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    let stride = (w * 3 + 3) & !3;
    let mut dib = vec![0u8; stride * h];

    for y in 0..h {
        let row_dst = &mut dib[y * stride..y * stride + w * 3];
        for x in 0..w {
            let px = rgb.get_pixel(x as u32, y as u32).0;
            row_dst[x * 3] = px[2]; // B
            row_dst[x * 3 + 1] = px[1]; // G
            row_dst[x * 3 + 2] = px[0]; // R
        }
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            // Negative height denotes a top-down DIB.
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB.0,
            biSizeImage: dib.len() as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: Default::default(),
    };

    (dib, bmi)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pwstr_to_string(ptr: windows::core::PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: Pointer comes from PRINTER_INFO_2W buffer populated by EnumPrintersW.
    unsafe { ptr.to_string() }.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    #[test]
    fn prefers_saved_or_canon_printer() {
        let printers = vec![
            PrinterDevice {
                name: "Microsoft Print to PDF".to_owned(),
                driver_name: "Microsoft Print To PDF".to_owned(),
                port_name: "PORTPROMPT:".to_owned(),
                is_offline: false,
                is_paper_out: false,
            },
            PrinterDevice {
                name: "Canon G2010 series".to_owned(),
                driver_name: "Canon G2010 series Printer".to_owned(),
                port_name: "USB001".to_owned(),
                is_offline: false,
                is_paper_out: false,
            },
        ];

        assert_eq!(pick_default_printer_index(&printers, None), Some(1));
        assert_eq!(
            pick_default_printer_index(&printers, Some("Microsoft Print to PDF")),
            Some(0)
        );
        assert_eq!(pick_default_printer_index(&[], None), None);
    }

    #[test]
    fn fit_to_page_centers_and_preserves_aspect_ratio() {
        let (x, y, w, h) = compute_print_rect(
            1000,
            2000,
            4000,
            4000,
            600,
            600,
            300,
            PrintScaling::FitToPage,
        );
        assert_eq!(w, 2000);
        assert_eq!(h, 4000);
        assert_eq!(x, 1000);
        assert_eq!(y, 0);
    }

    #[test]
    fn actual_size_scales_by_printer_over_scan_dpi() {
        let (_x, _y, w, h) = compute_print_rect(
            300,
            600,
            4800,
            6600,
            600,
            600,
            300,
            PrintScaling::ActualSize,
        );
        assert_eq!(w, 600);
        assert_eq!(h, 1200);
    }

    #[test]
    fn dib_converts_rgb_to_bgr_with_4_byte_stride() {
        let mut img = RgbImage::new(1, 2);
        img.put_pixel(0, 0, Rgb([10, 20, 30]));
        img.put_pixel(0, 1, Rgb([40, 50, 60]));
        let (dib, bmi) = build_bgr24_dib(&DynamicImage::ImageRgb8(img));
        assert_eq!(bmi.bmiHeader.biHeight, -2);
        // 1 pixel * 3 bytes padded to 4-byte stride = 4 bytes per row
        assert_eq!(dib.len(), 8);
        assert_eq!(&dib[0..3], &[30, 20, 10]);
        assert_eq!(&dib[4..7], &[60, 50, 40]);
    }
}
