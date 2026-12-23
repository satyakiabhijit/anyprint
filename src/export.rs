use crate::error::AppError;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref};
use std::fs;
use std::path::{Path, PathBuf};

/// Saves a single full-resolution image as a PNG file.
pub fn save_as_png(image: &DynamicImage, path: &Path) -> Result<(), AppError> {
    image
        .save_with_format(path, ImageFormat::Png)
        .map_err(|e| AppError::Processing(format!("Failed to save PNG: {e}")))
}

/// Saves one or more full-resolution images as PNG file(s).
/// For multiple pages, writes `<stem>_page1.png`, `<stem>_page2.png`, etc.
pub fn save_pages_as_png(pages: &[DynamicImage], path: &Path) -> Result<Vec<PathBuf>, AppError> {
    if pages.is_empty() {
        return Err(AppError::Processing("No pages to save.".to_owned()));
    }
    if pages.len() == 1 {
        save_as_png(&pages[0], path)?;
        return Ok(vec![path.to_path_buf()]);
    }

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("scanned-page");

    let mut saved = Vec::with_capacity(pages.len());
    for (idx, img) in pages.iter().enumerate() {
        let page_path = parent.join(format!("{stem}_page{}.png", idx + 1));
        save_as_png(img, &page_path)?;
        saved.push(page_path);
    }
    Ok(saved)
}

/// Saves a single full-resolution image as a single-page PDF sized to its physical DPI.
#[cfg_attr(not(test), allow(dead_code))]
pub fn save_as_pdf(image: &DynamicImage, dpi: u32, path: &Path) -> Result<(), AppError> {
    save_pages_as_pdf(&[(image.clone(), dpi)], path)
}

/// Saves one or more `(DynamicImage, dpi)` pages into a single multi-page PDF.
pub fn save_pages_as_pdf(pages: &[(DynamicImage, u32)], path: &Path) -> Result<(), AppError> {
    if pages.is_empty() {
        return Err(AppError::Processing("No pages to export.".to_owned()));
    }

    let mut pdf = Pdf::new();
    let catalog_id = Ref::new(1);
    let pages_id = Ref::new(2);

    let mut next_id = 3_i32;
    let mut page_refs = Vec::with_capacity(pages.len());

    // Pre-allocate Ref IDs for every page, content stream, and image XObject.
    struct PageRefs {
        page_id: Ref,
        content_id: Ref,
        image_id: Ref,
    }
    let mut refs_list = Vec::with_capacity(pages.len());
    for _ in pages {
        let page_id = Ref::new(next_id);
        let content_id = Ref::new(next_id + 1);
        let image_id = Ref::new(next_id + 2);
        next_id += 3;
        page_refs.push(page_id);
        refs_list.push(PageRefs {
            page_id,
            content_id,
            image_id,
        });
    }

    pdf.catalog(catalog_id).pages(pages_id);
    pdf.pages(pages_id)
        .kids(page_refs)
        .count(pages.len() as i32);

    let image_name = Name(b"Im0");

    for ((image, dpi), refs) in pages.iter().zip(refs_list.iter()) {
        let rgb = image.to_rgb8();
        let (w, h) = (rgb.width(), rgb.height());

        let mut jpeg_bytes = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut jpeg_bytes, 92);
        encoder
            .encode(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)
            .map_err(|e| AppError::Processing(format!("Failed to encode PDF image: {e}")))?;

        let safe_dpi = (*dpi).max(72) as f32;
        let page_w_pt = (w as f32 * 72.0) / safe_dpi;
        let page_h_pt = (h as f32 * 72.0) / safe_dpi;

        let mut page = pdf.page(refs.page_id);
        page.parent(pages_id);
        page.media_box(Rect::new(0.0, 0.0, page_w_pt, page_h_pt));
        page.contents(refs.content_id);
        page.resources().x_objects().pair(image_name, refs.image_id);
        page.finish();

        let mut img_obj = pdf.image_xobject(refs.image_id, &jpeg_bytes);
        img_obj.filter(Filter::DctDecode);
        img_obj.width(w as i32);
        img_obj.height(h as i32);
        img_obj.color_space().device_rgb();
        img_obj.bits_per_component(8);
        img_obj.finish();

        let mut content = Content::new();
        content.save_state();
        content.transform([page_w_pt, 0.0, 0.0, page_h_pt, 0.0, 0.0]);
        content.x_object(image_name);
        content.restore_state();
        pdf.stream(refs.content_id, &content.finish());
    }

    fs::write(path, pdf.finish())
        .map_err(|e| AppError::Processing(format!("Failed to write PDF file: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    #[test]
    fn pdf_export_writes_valid_pdf_header_and_eof() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(16, 16, Rgb([200, 100, 50])));
        let tmp = std::env::temp_dir().join("scan_and_print_test_export.pdf");
        let res = save_as_pdf(&img, 300, &tmp);
        assert!(res.is_ok());

        let bytes = fs::read(&tmp).unwrap_or_default();
        let _ = fs::remove_file(&tmp);

        assert!(bytes.starts_with(b"%PDF-"));
        assert!(bytes.ends_with(b"%%EOF\n") || bytes.ends_with(b"%%EOF"));
    }

    #[test]
    fn multi_page_pdf_contains_expected_page_count() {
        let p1 = (
            DynamicImage::ImageRgb8(RgbImage::from_pixel(16, 20, Rgb([200, 100, 50]))),
            300,
        );
        let p2 = (
            DynamicImage::ImageRgb8(RgbImage::from_pixel(24, 16, Rgb([50, 120, 200]))),
            600,
        );
        let tmp = std::env::temp_dir().join("scan_and_print_test_multipage.pdf");
        let res = save_pages_as_pdf(&[p1, p2], &tmp);
        assert!(res.is_ok());

        let bytes = fs::read(&tmp).unwrap_or_default();
        let _ = fs::remove_file(&tmp);

        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Count 2"));
    }
}
