use crate::error::AppError;
use image::DynamicImage;
use std::fs;
use std::path::Path;
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

const TARGET_IMPORT_DPI: f32 = 300.0;
const MAX_IMPORT_EDGE_PX: f32 = 3600.0;

/// Single imported page ready for AnyPrint preview, editing, and printing.
pub struct ImportedPage {
    pub image: DynamicImage,
    pub dpi: u32,
}

struct WinRtGuard {
    should_uninit: bool,
}

impl WinRtGuard {
    fn init() -> Result<Self, AppError> {
        // SAFETY: Standard WinRT MTA initialization for the worker thread.
        let res = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        match res {
            Ok(()) => Ok(Self {
                should_uninit: true,
            }),
            Err(e) if e.code() == RPC_E_CHANGED_MODE => Ok(Self {
                should_uninit: false,
            }),
            Err(e) => Err(AppError::Processing(format!(
                "Failed to initialize Windows PDF runtime: {e}"
            ))),
        }
    }
}

impl Drop for WinRtGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches a successful RoInitialize on the same thread.
            unsafe {
                RoUninitialize();
            }
        }
    }
}

/// Returns true if the path extension is supported for drag-and-drop or File -> Open.
pub fn is_supported_import_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "pdf" | "png" | "jpg" | "jpeg" | "bmp" | "tif" | "tiff"
    )
}

/// Imports a dropped or selected PDF or image file into one or more `(DynamicImage, dpi)` pages.
pub fn import_file<F>(path: &Path, mut on_progress: F) -> Result<Vec<ImportedPage>, AppError>
where
    F: FnMut(f32, &str),
{
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "pdf" {
        import_pdf_pages(path, on_progress)
    } else if matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "bmp" | "tif" | "tiff"
    ) {
        on_progress(0.25, "Opening image...");
        let image = image::open(path)
            .map_err(|e| AppError::Processing(format!("Could not open image file: {e}")))?;
        on_progress(1.0, "Image loaded.");
        Ok(vec![ImportedPage { image, dpi: 300 }])
    } else {
        Err(AppError::Processing(
            "Unsupported file type. Drop a PDF, PNG, JPG, BMP, or TIFF file.".to_owned(),
        ))
    }
}

/// Renders all pages of a PDF file using the built-in Windows 10/11 `Windows.Data.Pdf` runtime.
pub fn import_pdf_pages<F>(path: &Path, mut on_progress: F) -> Result<Vec<ImportedPage>, AppError>
where
    F: FnMut(f32, &str),
{
    let _winrt = WinRtGuard::init()?;

    on_progress(0.05, "Reading PDF file...");
    let pdf_bytes = fs::read(path)
        .map_err(|e| AppError::Processing(format!("Could not read PDF file: {e}")))?;
    if pdf_bytes.is_empty() {
        return Err(AppError::Processing("The PDF file is empty.".to_owned()));
    }

    let input_stream = InMemoryRandomAccessStream::new()
        .map_err(|e| AppError::Processing(format!("Failed to create PDF stream: {e}")))?;
    let writer = DataWriter::CreateDataWriter(&input_stream)
        .map_err(|e| AppError::Processing(format!("Failed to prepare PDF writer: {e}")))?;
    writer
        .WriteBytes(&pdf_bytes)
        .map_err(|e| AppError::Processing(format!("Failed to buffer PDF bytes: {e}")))?;
    writer
        .StoreAsync()
        .and_then(|op| op.get())
        .map_err(|e| AppError::Processing(format!("Failed to store PDF stream: {e}")))?;
    writer
        .FlushAsync()
        .and_then(|op| op.get())
        .map_err(|e| AppError::Processing(format!("Failed to flush PDF stream: {e}")))?;
    let _ = writer.DetachStream();
    input_stream
        .Seek(0)
        .map_err(|e| AppError::Processing(format!("Failed to rewind PDF stream: {e}")))?;

    let pdf_doc = PdfDocument::LoadFromStreamAsync(&input_stream)
        .and_then(|op| op.get())
        .map_err(|e| {
            AppError::Processing(format!(
                "Could not open PDF (it may be corrupted or password-protected): {e}"
            ))
        })?;

    let page_count = pdf_doc
        .PageCount()
        .map_err(|e| AppError::Processing(format!("Failed to read PDF page count: {e}")))?;
    if page_count == 0 {
        return Err(AppError::Processing(
            "The PDF document contains no pages.".to_owned(),
        ));
    }

    let mut pages = Vec::with_capacity(page_count as usize);

    for idx in 0..page_count {
        let pct = 0.10 + (idx as f32 / page_count as f32) * 0.85;
        on_progress(
            pct,
            &format!("Importing PDF page {} of {}...", idx + 1, page_count),
        );

        let page = pdf_doc.GetPage(idx).map_err(|e| {
            AppError::Processing(format!("Failed to load PDF page {}: {e}", idx + 1))
        })?;
        let size = page
            .Size()
            .map_err(|e| AppError::Processing(format!("Failed to read PDF page size: {e}")))?;

        let raw_scale = TARGET_IMPORT_DPI / 96.0;
        let max_dim = size.Width.max(size.Height).max(1.0);
        let scale = if max_dim * raw_scale > MAX_IMPORT_EDGE_PX {
            MAX_IMPORT_EDGE_PX / max_dim
        } else {
            raw_scale
        };

        let target_w = ((size.Width * scale).round() as u32).max(1);
        let target_h = ((size.Height * scale).round() as u32).max(1);
        let effective_dpi = ((96.0 * scale).round() as u32).clamp(72, 600);

        let out_stream = InMemoryRandomAccessStream::new()
            .map_err(|e| AppError::Processing(format!("Failed to allocate page stream: {e}")))?;
        let options = PdfPageRenderOptions::new()
            .map_err(|e| AppError::Processing(format!("Failed to configure PDF render: {e}")))?;
        options
            .SetDestinationWidth(target_w)
            .map_err(|e| AppError::Processing(format!("Failed to set PDF render width: {e}")))?;
        options
            .SetDestinationHeight(target_h)
            .map_err(|e| AppError::Processing(format!("Failed to set PDF render height: {e}")))?;

        page.RenderWithOptionsToStreamAsync(&out_stream, &options)
            .and_then(|op| op.get())
            .map_err(|e| {
                AppError::Processing(format!("Failed to render PDF page {}: {e}", idx + 1))
            })?;

        let stream_size = out_stream
            .Size()
            .map_err(|e| AppError::Processing(format!("Failed to inspect rendered page: {e}")))?
            as u32;
        out_stream
            .Seek(0)
            .map_err(|e| AppError::Processing(format!("Failed to rewind rendered page: {e}")))?;

        let reader = DataReader::CreateDataReader(&out_stream)
            .map_err(|e| AppError::Processing(format!("Failed to create page reader: {e}")))?;
        reader
            .LoadAsync(stream_size)
            .and_then(|op| op.get())
            .map_err(|e| AppError::Processing(format!("Failed to load rendered bytes: {e}")))?;

        let mut png_bytes = vec![0u8; stream_size as usize];
        reader
            .ReadBytes(&mut png_bytes)
            .map_err(|e| AppError::Processing(format!("Failed to read rendered bytes: {e}")))?;

        let image = image::load_from_memory(&png_bytes).map_err(|e| {
            AppError::Processing(format!(
                "Failed to decode rendered PDF page {}: {e}",
                idx + 1
            ))
        })?;

        pages.push(ImportedPage {
            image,
            dpi: effective_dpi,
        });
    }

    on_progress(1.0, "PDF imported.");
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::save_pages_as_pdf;
    use image::{Rgb, RgbImage};

    #[test]
    fn recognizes_supported_import_extensions() {
        assert!(is_supported_import_file(Path::new("doc.pdf")));
        assert!(is_supported_import_file(Path::new("SCAN.PDF")));
        assert!(is_supported_import_file(Path::new("photo.png")));
        assert!(is_supported_import_file(Path::new("page.jpg")));
        assert!(!is_supported_import_file(Path::new("notes.txt")));
    }

    #[test]
    fn imports_multi_page_pdf_rendered_by_export() {
        let p1 = (
            DynamicImage::ImageRgb8(RgbImage::from_pixel(200, 300, Rgb([240, 240, 240]))),
            300,
        );
        let p2 = (
            DynamicImage::ImageRgb8(RgbImage::from_pixel(300, 200, Rgb([220, 230, 240]))),
            300,
        );
        let tmp = std::env::temp_dir().join("anyprint_test_import_multipage.pdf");
        let saved = save_pages_as_pdf(&[p1, p2], &tmp);
        assert!(saved.is_ok());

        let imported = import_pdf_pages(&tmp, |_, _| {});
        let _ = fs::remove_file(&tmp);

        assert!(imported.is_ok(), "PDF import failed: {:?}", imported.err());
        if let Ok(pages) = imported {
            assert_eq!(pages.len(), 2);
            assert!(pages[0].image.height() > pages[0].image.width());
            assert!(pages[1].image.width() > pages[1].image.height());
        }
    }
}
