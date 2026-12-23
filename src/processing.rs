use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageBuffer, Rgb, RgbImage};
use imageproc::filter::gaussian_blur_f32;
use serde::{Deserialize, Serialize};

/// Normalized crop rectangle in `[0.0, 1.0]` coordinates relative to the rotated image.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CropRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Default for CropRect {
    fn default() -> Self {
        Self {
            left: 0.0,
            top: 0.0,
            right: 1.0,
            bottom: 1.0,
        }
    }
}

impl CropRect {
    /// Returns true if the crop covers the entire image.
    pub fn is_full(self) -> bool {
        self.left <= 0.001 && self.top <= 0.001 && self.right >= 0.999 && self.bottom >= 0.999
    }

    /// Clamps coordinates to valid `[0.0, 1.0]` bounds with a minimum 2% size.
    pub fn sanitized(self) -> Self {
        let l = self.left.clamp(0.0, 0.98);
        let t = self.top.clamp(0.0, 0.98);
        let r = self.right.clamp(l + 0.02, 1.0);
        let b = self.bottom.clamp(t + 0.02, 1.0);
        Self {
            left: l,
            top: t,
            right: r,
            bottom: b,
        }
    }
}

/// Normalized 2D point in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point2 {
    pub x: f32,
    pub y: f32,
}

impl Point2 {
    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn clamped(self) -> Self {
        Self {
            x: self.x.clamp(0.0, 1.0),
            y: self.y.clamp(0.0, 1.0),
        }
    }
}

/// Four normalized `[0.0, 1.0]` corners in `(top_left, top_right, bottom_right, bottom_left)`
/// order relative to the rotated image, used for 4-corner perspective correction.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PerspectiveQuad {
    pub tl: Point2,
    pub tr: Point2,
    pub br: Point2,
    pub bl: Point2,
}

impl Default for PerspectiveQuad {
    fn default() -> Self {
        Self {
            tl: Point2::new(0.05, 0.05),
            tr: Point2::new(0.95, 0.05),
            br: Point2::new(0.95, 0.95),
            bl: Point2::new(0.05, 0.95),
        }
    }
}

impl PerspectiveQuad {
    /// Initializes a 4-corner quad from an axis-aligned `CropRect`.
    pub fn from_crop_rect(crop: CropRect) -> Self {
        let c = crop.sanitized();
        Self {
            tl: Point2::new(c.left, c.top),
            tr: Point2::new(c.right, c.top),
            br: Point2::new(c.right, c.bottom),
            bl: Point2::new(c.left, c.bottom),
        }
    }

    pub fn corners(&self) -> [Point2; 4] {
        [self.tl, self.tr, self.br, self.bl]
    }

    pub fn set_corner(&mut self, index: usize, pt: Point2) {
        let clamped = pt.clamped();
        match index {
            0 => self.tl = clamped,
            1 => self.tr = clamped,
            2 => self.br = clamped,
            3 => self.bl = clamped,
            _ => {}
        }
    }
}

/// All non-destructive edits applied to a scanned page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditParams {
    /// Brightness offset in `[-1.0, 1.0]` (0.0 = neutral).
    pub brightness: f32,
    /// Contrast adjustment in `[-1.0, 1.0]` (0.0 = neutral).
    pub contrast: f32,
    /// Black point / shadow deepening in `[0.0, 1.0]` (0.0 = off).
    pub black_point: f32,
    /// Highlights / white-point bleaching in `[0.0, 1.0]` (0.0 = off).
    pub highlights: f32,
    /// Unsharp-mask sharpness in `[0.0, 2.0]` (0.0 = off).
    pub sharpness: f32,
    /// Colour intensity (saturation) multiplier in `[0.0, 2.0]` (1.0 = neutral).
    pub color_intensity: f32,
    /// Colour warmth / temperature in `[-1.0, 1.0]` (negative = cooler, positive = warmer).
    pub warmth: f32,
    /// One-click document enhancement (adaptive levels + text darkening).
    pub enhance_document: bool,
    /// Clockwise rotation in 90-degree steps (`0`, `1`, `2`, `3`).
    pub rotation_steps: u8,
    /// Normalized crop applied after rotation.
    pub crop: CropRect,
    /// Optional 4-corner perspective crop applied after rotation (takes precedence over `crop`).
    #[serde(default)]
    pub perspective_quad: Option<PerspectiveQuad>,
}

impl Default for EditParams {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 0.0,
            black_point: 0.0,
            highlights: 0.0,
            sharpness: 0.0,
            color_intensity: 1.0,
            warmth: 0.0,
            enhance_document: false,
            rotation_steps: 0,
            crop: CropRect::default(),
            perspective_quad: None,
        }
    }
}

impl EditParams {
    /// Normal Document enhancement preset: gentle detailing across all sliders
    /// (less aggressive than Bank Passbook, keeps upright orientation and natural tones).
    pub fn normal_doc_preset() -> Self {
        Self {
            brightness: -0.04,
            contrast: 0.12,
            black_point: 0.06,
            highlights: 0.10,
            sharpness: 0.18,
            color_intensity: 1.15,
            warmth: -0.05,
            enhance_document: false,
            rotation_steps: 0,
            crop: CropRect::default(),
            perspective_quad: None,
        }
    }

    /// Default Bank Passbook enhancement preset tuned for Canon G2010 passbook scans:
    /// - Rotate 90° CW so landscape passbook text reads upright
    /// - Chroma-aware document enhancement (darkens faint dot-matrix text without crushing photo/stamps)
    /// - Brightness -10 (applied before contrast so thin dots stay dark), Contrast +18, Black Point +10, Highlights +8
    /// - Sharpness +30 (connects dot-matrix characters), Warmth -15, Colour Intensity 130%
    pub fn bank_passbook_preset() -> Self {
        Self {
            brightness: -0.10,
            contrast: 0.18,
            black_point: 0.10,
            highlights: 0.08,
            sharpness: 0.30,
            color_intensity: 1.30,
            warmth: -0.15,
            enhance_document: true,
            rotation_steps: 1,
            crop: CropRect::default(),
            perspective_quad: None,
        }
    }

    /// Returns true if no tonal/colour/filter adjustments are active.
    pub fn is_tonal_identity(&self) -> bool {
        !self.enhance_document
            && self.brightness.abs() < 1e-4
            && self.contrast.abs() < 1e-4
            && self.black_point < 1e-4
            && self.highlights < 1e-4
            && self.sharpness < 1e-4
            && (self.color_intensity - 1.0).abs() < 1e-4
            && self.warmth.abs() < 1e-4
    }

    /// Rotates 90 degrees clockwise.
    pub fn rotate_cw(&mut self) {
        self.rotation_steps = (self.rotation_steps + 1) % 4;
    }

    /// Rotates 90 degrees counter-clockwise.
    pub fn rotate_ccw(&mut self) {
        self.rotation_steps = (self.rotation_steps + 3) % 4;
    }
}

/// Builds a downscaled proxy image for fast live slider previews.
pub fn make_preview_proxy(original: &DynamicImage, max_edge: u32) -> DynamicImage {
    if original.width().max(original.height()) <= max_edge {
        original.clone()
    } else {
        original.resize(max_edge, max_edge, FilterType::Triangle)
    }
}

/// Automatically detects the document bounds on the scanner glass, ignoring outer scanner-lid
/// edge shadows and isolated dust specks while preserving full document margins.
pub fn auto_crop_document(source: &DynamicImage, rotation_steps: u8) -> CropRect {
    let rotated = match rotation_steps % 4 {
        1 => source.rotate90(),
        2 => source.rotate180(),
        3 => source.rotate270(),
        _ => source.clone(),
    };

    let small = make_preview_proxy(&rotated, 360).to_rgb8();
    let (w, h) = small.dimensions();
    if w < 32 || h < 32 {
        return CropRect::default();
    }

    // Ignore outermost 2.5% where flatbed bezel shadows appear.
    let margin_x = ((w as f32 * 0.025).round() as u32).max(2);
    let margin_y = ((h as f32 * 0.025).round() as u32).max(2);
    let x0 = margin_x;
    let y0 = margin_y;
    let x1 = w.saturating_sub(margin_x);
    let y1 = h.saturating_sub(margin_y);
    if x1 <= x0 + 16 || y1 <= y0 + 16 {
        return CropRect::default();
    }

    // Light 3x3 box blur on luma to suppress single-pixel scanner grain/dust.
    let mut luma = vec![0i16; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let p = small.get_pixel(x, y).0;
            let l = (0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2]))
                .round() as i16;
            luma[(y * w + x) as usize] = l;
        }
    }
    let mut smooth_luma = luma.clone();
    for y in 1..(h - 1) {
        for x in 1..(w - 1) {
            let mut sum = 0i32;
            for dy in -1..=1_i32 {
                for dx in -1..=1_i32 {
                    let ny = (y as i32 + dy) as u32;
                    let nx = (x as i32 + dx) as u32;
                    sum += i32::from(luma[(ny * w + nx) as usize]);
                }
            }
            smooth_luma[(y * w + x) as usize] = (sum / 9) as i16;
        }
    }

    // Sample the 4 inner corner patches to estimate scanner-lid RGB background.
    // Taking the 80th percentile brightest corner handles documents pressed against 1-2 glass edges.
    let patch = ((w.min(h) as f32) * 0.05).round().max(4.0) as u32;
    let corner_starts = [
        (x0, y0),
        (x1.saturating_sub(patch), y0),
        (x0, y1.saturating_sub(patch)),
        (x1.saturating_sub(patch), y1.saturating_sub(patch)),
    ];
    let mut corner_samples: Vec<(i16, i16, i16, i16)> = Vec::new();
    for (cx, cy) in corner_starts {
        let mut rs = Vec::new();
        let mut gs = Vec::new();
        let mut bs = Vec::new();
        for y in cy..(cy + patch).min(y1) {
            for x in cx..(cx + patch).min(x1) {
                let p = small.get_pixel(x, y).0;
                rs.push(i16::from(p[0]));
                gs.push(i16::from(p[1]));
                bs.push(i16::from(p[2]));
            }
        }
        if !rs.is_empty() {
            rs.sort_unstable();
            gs.sort_unstable();
            bs.sort_unstable();
            let mid = rs.len() / 2;
            let lum = (rs[mid] + gs[mid] + bs[mid]) / 3;
            corner_samples.push((lum, rs[mid], gs[mid], bs[mid]));
        }
    }
    corner_samples.sort_by_key(|c| c.0);
    let (_, bg_r, bg_g, bg_b) = corner_samples
        .get((corner_samples.len() * 3) / 4)
        .copied()
        .unwrap_or((248, 248, 248, 248));

    let mut row_hits = vec![0u32; h as usize];
    let mut col_hits = vec![0u32; w as usize];

    for y in (y0 + 1)..(y1 - 1) {
        for x in (x0 + 1)..(x1 - 1) {
            let p = small.get_pixel(x, y).0;
            let color_dist = (i16::from(p[0]) - bg_r).abs()
                + (i16::from(p[1]) - bg_g).abs()
                + (i16::from(p[2]) - bg_b).abs();

            let idx = (y * w + x) as usize;
            let gx = (smooth_luma[idx + 1] - smooth_luma[idx - 1]).abs();
            let gy = (smooth_luma[idx + w as usize] - smooth_luma[idx - w as usize]).abs();
            let edge = gx + gy;

            if color_dist > 24 || edge > 18 {
                row_hits[y as usize] += 1;
                col_hits[x as usize] += 1;
            }
        }
    }

    let inner_w = (x1 - x0) as f32;
    let inner_h = (y1 - y0) as f32;
    let min_row_hits = (inner_w * 0.025).max(4.0) as u32;
    let min_col_hits = (inner_h * 0.025).max(4.0) as u32;

    let Some((t, b)) = find_main_span(&row_hits, y0 as usize, y1 as usize, min_row_hits) else {
        return CropRect::default();
    };
    let Some((l, r)) = find_main_span(&col_hits, x0 as usize, x1 as usize, min_col_hits) else {
        return CropRect::default();
    };

    if r <= l + 14 || b <= t + 14 {
        return CropRect::default();
    }

    // Add 2.0% safety padding so outer borders and slight page skew are preserved.
    let pad = 0.020_f32;
    let crop = CropRect {
        left: (l as f32 / w as f32) - pad,
        top: (t as f32 / h as f32) - pad,
        right: ((r + 1) as f32 / w as f32) + pad,
        bottom: ((b + 1) as f32 / h as f32) + pad,
    }
    .sanitized();

    // If the document already fills >= 93% of both axes, keep full frame cleanly.
    if (crop.right - crop.left) >= 0.93 && (crop.bottom - crop.top) >= 0.93 {
        return CropRect::default();
    }

    crop
}

/// Finds the primary contiguous document span along an axis, skipping thin isolated
/// scanner-lid shadow streaks near the edges separated by a clean gap.
fn find_main_span(
    hits: &[u32],
    start: usize,
    end: usize,
    threshold: u32,
) -> Option<(usize, usize)> {
    let len = end.saturating_sub(start);
    if len < 10 {
        return None;
    }

    // Allow small internal blank-line gaps (up to 4% of axis length) inside a document.
    let max_gap = (len as f32 * 0.04).round().max(4.0) as usize;
    let mut spans: Vec<(usize, usize, u32)> = Vec::new();
    let mut cur_start: Option<usize> = None;
    let mut last_active = 0usize;
    let mut total_hits = 0u32;

    for (i, &h) in hits.iter().enumerate().take(end).skip(start) {
        if h >= threshold {
            if cur_start.is_none() {
                cur_start = Some(i);
                total_hits = 0;
            }
            last_active = i;
            total_hits = total_hits.saturating_add(h);
        } else if let Some(s) = cur_start {
            if i - last_active > max_gap {
                spans.push((s, last_active, total_hits));
                cur_start = None;
            }
        }
    }
    if let Some(s) = cur_start {
        spans.push((s, last_active, total_hits));
    }

    if spans.is_empty() {
        return None;
    }

    // Keep spans that are substantial parts of the document (>= 6% thick and >= 20% of main body mass)
    // so thin scanner-lid shadow streaks separated by white glass are discarded.
    let max_mass = spans.iter().map(|s| s.2).max().unwrap_or(0);
    let min_span_thickness = (len as f32 * 0.06).max(6.0) as usize;

    let significant: Vec<(usize, usize)> = spans
        .into_iter()
        .filter(|&(s, e, mass)| {
            let thick = e.saturating_sub(s) + 1;
            thick >= min_span_thickness && mass.saturating_mul(5) >= max_mass
        })
        .map(|(s, e, _)| (s, e))
        .collect();

    let first = significant.first()?.0;
    let last = significant.last()?.1;
    Some((first, last))
}

/// Applies geometry (rotation + 4-corner perspective warp or axis-aligned crop) only.
/// Used for "Hold to Compare" with the original scan.
pub fn apply_geometry(source: &DynamicImage, params: &EditParams) -> DynamicImage {
    let rotated = match params.rotation_steps % 4 {
        1 => source.rotate90(),
        2 => source.rotate180(),
        3 => source.rotate270(),
        _ => source.clone(),
    };

    if let Some(quad) = params.perspective_quad {
        if let Some(warped) = warp_perspective(&rotated, quad) {
            return warped;
        }
    }

    let crop = params.crop.sanitized();
    if crop.is_full() {
        return rotated;
    }

    let (w, h) = rotated.dimensions();
    let x = ((crop.left * w as f32).round() as u32).min(w.saturating_sub(1));
    let y = ((crop.top * h as f32).round() as u32).min(h.saturating_sub(1));
    let cw = (((crop.right - crop.left) * w as f32).round() as u32)
        .max(1)
        .min(w.saturating_sub(x));
    let ch = (((crop.bottom - crop.top) * h as f32).round() as u32)
        .max(1)
        .min(h.saturating_sub(y));

    rotated.crop_imm(x, y, cw, ch)
}

/// Rectifies a quadrilateral `PerspectiveQuad` into a straight rectangular image
/// using a planar homography and bilinear interpolation.
pub fn warp_perspective(source: &DynamicImage, quad: PerspectiveQuad) -> Option<DynamicImage> {
    let (src_w, src_h) = source.dimensions();
    if src_w < 4 || src_h < 4 {
        return None;
    }

    let fw = (src_w - 1) as f64;
    let fh = (src_h - 1) as f64;

    let src_pts = [
        (
            quad.tl.x.clamp(0.0, 1.0) as f64 * fw,
            quad.tl.y.clamp(0.0, 1.0) as f64 * fh,
        ),
        (
            quad.tr.x.clamp(0.0, 1.0) as f64 * fw,
            quad.tr.y.clamp(0.0, 1.0) as f64 * fh,
        ),
        (
            quad.br.x.clamp(0.0, 1.0) as f64 * fw,
            quad.br.y.clamp(0.0, 1.0) as f64 * fh,
        ),
        (
            quad.bl.x.clamp(0.0, 1.0) as f64 * fw,
            quad.bl.y.clamp(0.0, 1.0) as f64 * fh,
        ),
    ];

    let dist = |a: (f64, f64), b: (f64, f64)| -> f64 {
        ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
    };

    let out_w = dist(src_pts[0], src_pts[1])
        .max(dist(src_pts[3], src_pts[2]))
        .round()
        .clamp(16.0, src_w as f64 * 1.5) as u32;
    let out_h = dist(src_pts[0], src_pts[3])
        .max(dist(src_pts[1], src_pts[2]))
        .round()
        .clamp(16.0, src_h as f64 * 1.5) as u32;

    let dst_pts = [
        (0.0, 0.0),
        ((out_w - 1) as f64, 0.0),
        ((out_w - 1) as f64, (out_h - 1) as f64),
        (0.0, (out_h - 1) as f64),
    ];

    let h = solve_homography(dst_pts, src_pts)?;
    let src_rgb = source.to_rgb8();
    let src_raw = src_rgb.as_raw();
    let stride = src_w as usize * 3;
    let max_x = (src_w - 1) as f64;
    let max_y = (src_h - 1) as f64;

    let mut out = RgbImage::new(out_w, out_h);

    for dy in 0..out_h {
        let fdy = dy as f64;
        for dx in 0..out_w {
            let fdx = dx as f64;
            let denom = h[6] * fdx + h[7] * fdy + 1.0;
            if denom.abs() < 1e-8 {
                continue;
            }
            let sx = ((h[0] * fdx + h[1] * fdy + h[2]) / denom).clamp(0.0, max_x);
            let sy = ((h[3] * fdx + h[4] * fdy + h[5]) / denom).clamp(0.0, max_y);

            let x0 = sx.floor() as usize;
            let y0 = sy.floor() as usize;
            let x1 = (x0 + 1).min(src_w as usize - 1);
            let y1 = (y0 + 1).min(src_h as usize - 1);
            let fx = sx - x0 as f64;
            let fy = sy - y0 as f64;

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            let i00 = y0 * stride + x0 * 3;
            let i10 = y0 * stride + x1 * 3;
            let i01 = y1 * stride + x0 * 3;
            let i11 = y1 * stride + x1 * 3;

            let mut px = [0u8; 3];
            for c in 0..3 {
                let v = f64::from(src_raw[i00 + c]) * w00
                    + f64::from(src_raw[i10 + c]) * w10
                    + f64::from(src_raw[i01 + c]) * w01
                    + f64::from(src_raw[i11 + c]) * w11;
                px[c] = v.round().clamp(0.0, 255.0) as u8;
            }
            out.put_pixel(dx, dy, Rgb(px));
        }
    }

    Some(DynamicImage::ImageRgb8(out))
}

/// Solves for the 3x3 planar homography mapping `from` -> `to` (`h[8] == 1.0`).
fn solve_homography(from: [(f64, f64); 4], to: [(f64, f64); 4]) -> Option<[f64; 8]> {
    let mut a = [[0.0_f64; 9]; 8];
    for i in 0..4 {
        let (x, y) = from[i];
        let (u, v) = to[i];
        let r0 = i * 2;
        let r1 = r0 + 1;
        a[r0] = [x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y, u];
        a[r1] = [0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y, v];
    }

    // Gaussian elimination with partial pivoting
    for col in 0..8 {
        let mut pivot_row = col;
        let mut max_val = a[col][col].abs();
        for (row, rdata) in a.iter().enumerate().skip(col + 1) {
            if rdata[col].abs() > max_val {
                max_val = rdata[col].abs();
                pivot_row = row;
            }
        }
        if max_val < 1e-10 {
            return None;
        }
        if pivot_row != col {
            a.swap(col, pivot_row);
        }

        let pivot = a[col][col];
        for val in a[col].iter_mut().skip(col) {
            *val /= pivot;
        }

        for row in 0..8 {
            if row == col {
                continue;
            }
            let factor = a[row][col];
            if factor.abs() > 1e-12 {
                for c in col..9 {
                    a[row][c] -= factor * a[col][c];
                }
            }
        }
    }

    let mut h = [0.0_f64; 8];
    for i in 0..8 {
        h[i] = a[i][8];
    }
    Some(h)
}

/// Applies the complete non-destructive edit pipeline to a copy of `source`.
/// Works identically on the preview proxy and on the full-resolution scan.
pub fn apply_edits(source: &DynamicImage, params: &EditParams) -> DynamicImage {
    let geo = apply_geometry(source, params);
    if params.is_tonal_identity() {
        return geo;
    }

    let mut rgb = geo.to_rgb8();

    if params.enhance_document {
        enhance_document_in_place(&mut rgb);
    }

    apply_tonal_and_color_in_place(&mut rgb, params);

    let total_sharpness = params.sharpness + if params.enhance_document { 0.35 } else { 0.0 };
    if total_sharpness > 0.01 {
        rgb = apply_unsharp_mask(&rgb, total_sharpness, 0.9);
    }

    DynamicImage::ImageRgb8(rgb)
}

/// Whitens paper background and darkens faint dot-matrix text without crushing colour photos/stamps.
fn enhance_document_in_place(rgb: &mut RgbImage) {
    let (ink_floor, paper_white) = estimate_ink_and_paper_levels(rgb);
    let inv_span = 1.0 / (paper_white - ink_floor).max(0.18);

    for pixel in rgb.pixels_mut() {
        let r = f32::from(pixel.0[0]) / 255.0;
        let g = f32::from(pixel.0[1]) / 255.0;
        let b = f32::from(pixel.0[2]) / 255.0;
        let lum = (0.299 * r + 0.587 * g + 0.114 * b).max(1e-5);
        let chroma = r.max(g).max(b) - r.min(g).min(b);

        let stretched = ((lum - ink_floor) * inv_span).clamp(0.0, 1.0);
        // Apply stronger darkening gamma to neutral/low-chroma ink (faint dot-matrix text)
        // while keeping coloured stamps and photos natural.
        let gamma = if chroma < 0.12 { 1.85_f32 } else { 1.15_f32 };
        let darkened = stretched.powf(gamma);
        let target_lum = if darkened > 0.92 {
            1.0
        } else {
            darkened / 0.92
        };

        let ratio = target_lum / lum;
        let nr = if target_lum >= 0.999 {
            1.0
        } else {
            (r * ratio).clamp(0.0, 1.0)
        };
        let ng = if target_lum >= 0.999 {
            1.0
        } else {
            (g * ratio).clamp(0.0, 1.0)
        };
        let nb = if target_lum >= 0.999 {
            1.0
        } else {
            (b * ratio).clamp(0.0, 1.0)
        };

        pixel.0[0] = (nr * 255.0).round() as u8;
        pixel.0[1] = (ng * 255.0).round() as u8;
        pixel.0[2] = (nb * 255.0).round() as u8;
    }
}

/// Estimates `(ink_floor, paper_white)` in `[0.0, 1.0]` from the luminance histogram.
fn estimate_ink_and_paper_levels(rgb: &RgbImage) -> (f32, f32) {
    let mut hist = [0u32; 256];
    let mut total = 0u32;

    for (idx, p) in rgb.pixels().enumerate() {
        if idx % 4 != 0 {
            continue;
        }
        let lum =
            (0.299 * f32::from(p.0[0]) + 0.587 * f32::from(p.0[1]) + 0.114 * f32::from(p.0[2]))
                .clamp(0.0, 255.0) as usize;
        hist[lum] += 1;
        total += 1;
    }

    if total == 0 {
        return (0.12, 0.88);
    }

    let p2_target = (total as f32 * 0.02).max(1.0) as u32;
    let p85_target = (total as f32 * 0.85) as u32;

    let mut accum = 0u32;
    let mut p2 = 30usize;
    let mut p85 = 225usize;
    let mut found_p2 = false;

    for (bin, &count) in hist.iter().enumerate() {
        accum += count;
        if !found_p2 && accum >= p2_target {
            p2 = bin;
            found_p2 = true;
        }
        if accum >= p85_target {
            p85 = bin;
            break;
        }
    }

    let ink_floor = ((p2 as f32 / 255.0) * 0.72).clamp(0.04, 0.50);
    let paper_white = (p85 as f32 / 255.0).clamp(ink_floor + 0.22, 0.95);
    (ink_floor, paper_white)
}

fn apply_tonal_and_color_in_place(rgb: &mut RgbImage, params: &EditParams) {
    let bp = (params.black_point.clamp(0.0, 1.0) * 0.45).clamp(0.0, 0.45);
    let wp = (1.0 - params.highlights.clamp(0.0, 1.0) * 0.45).clamp(bp + 0.15, 1.0);
    let adjust_levels = bp > 1e-4 || wp < 0.999;
    let inv_level_span = 1.0 / (wp - bp);

    let b = params.brightness.clamp(-1.0, 1.0) * 0.35;
    let c = if params.contrast >= 0.0 {
        1.0 + params.contrast.clamp(0.0, 1.0) * 1.6
    } else {
        1.0 + params.contrast.clamp(-1.0, 0.0) * 0.75
    };
    let adjust_brightness_contrast = b.abs() > 1e-4 || (c - 1.0).abs() > 1e-4;

    let sat = params.color_intensity.clamp(0.0, 2.0);
    let adjust_saturation = (sat - 1.0).abs() > 1e-4;

    let warmth = params.warmth.clamp(-1.0, 1.0);
    let adjust_warmth = warmth.abs() > 1e-4;

    if !adjust_levels && !adjust_brightness_contrast && !adjust_saturation && !adjust_warmth {
        return;
    }

    for pixel in rgb.pixels_mut() {
        let mut r = f32::from(pixel.0[0]) / 255.0;
        let mut g = f32::from(pixel.0[1]) / 255.0;
        let mut bl = f32::from(pixel.0[2]) / 255.0;

        if adjust_warmth {
            // Cooler (negative warmth) gently lowers red and raises blue to neutralize cream/pink paper cast.
            r = (r * (1.0 + warmth * 0.25)).clamp(0.0, 1.0);
            bl = (bl * (1.0 - warmth * 0.25)).clamp(0.0, 1.0);
        }

        if adjust_levels {
            r = ((r - bp) * inv_level_span).clamp(0.0, 1.0);
            g = ((g - bp) * inv_level_span).clamp(0.0, 1.0);
            bl = ((bl - bp) * inv_level_span).clamp(0.0, 1.0);
        }

        if adjust_brightness_contrast {
            // Apply brightness before contrast so lowering brightness keeps faint text dark under contrast.
            r = (((r + b) - 0.5) * c + 0.5).clamp(0.0, 1.0);
            g = (((g + b) - 0.5) * c + 0.5).clamp(0.0, 1.0);
            bl = (((bl + b) - 0.5) * c + 0.5).clamp(0.0, 1.0);
        }

        if adjust_saturation {
            let luma = 0.299 * r + 0.587 * g + 0.114 * bl;
            if sat > 1.0 {
                let extra = sat - 1.0;
                let max_c = r.max(g).max(bl);
                let min_c = r.min(g).min(bl);
                let chroma = max_c - min_c;
                let chroma_boost = 1.0 + extra * 1.6;
                let deepen = if luma < 0.94 && chroma > 0.02 {
                    1.0 - extra * 0.24 * (chroma * 2.0).clamp(0.15, 1.0)
                } else {
                    1.0
                };
                let target_luma = (luma * deepen).clamp(0.0, 1.0);
                r = (target_luma + (r - luma) * chroma_boost).clamp(0.0, 1.0);
                g = (target_luma + (g - luma) * chroma_boost).clamp(0.0, 1.0);
                bl = (target_luma + (bl - luma) * chroma_boost).clamp(0.0, 1.0);
            } else {
                r = (luma + (r - luma) * sat).clamp(0.0, 1.0);
                g = (luma + (g - luma) * sat).clamp(0.0, 1.0);
                bl = (luma + (bl - luma) * sat).clamp(0.0, 1.0);
            }
        }

        pixel.0[0] = (r * 255.0).round() as u8;
        pixel.0[1] = (g * 255.0).round() as u8;
        pixel.0[2] = (bl * 255.0).round() as u8;
    }
}

fn apply_unsharp_mask(rgb: &RgbImage, amount: f32, sigma: f32) -> RgbImage {
    let blurred = gaussian_blur_f32(rgb, sigma);
    let (w, h) = rgb.dimensions();
    let mut out = ImageBuffer::new(w, h);

    for (x, y, orig_px) in rgb.enumerate_pixels() {
        let blur_px = blurred.get_pixel(x, y);
        let mut channels = [0u8; 3];
        for i in 0..3 {
            let o = f32::from(orig_px.0[i]);
            let b = f32::from(blur_px.0[i]);
            let sharpened = (o + amount * (o - b)).clamp(0.0, 255.0);
            channels[i] = sharpened.round() as u8;
        }
        out.put_pixel(x, y, Rgb(channels));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn sample_rgb_image(w: u32, h: u32) -> DynamicImage {
        let mut img = RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 255) / w.max(1)) as u8;
                let g = ((y * 255) / h.max(1)) as u8;
                let b = 128u8;
                img.put_pixel(x, y, Rgb([r, g, b]));
            }
        }
        DynamicImage::ImageRgb8(img)
    }

    #[test]
    fn default_params_preserve_image() {
        let orig = sample_rgb_image(32, 24);
        let out = apply_edits(&orig, &EditParams::default());
        assert_eq!(orig.to_rgb8().as_raw(), out.to_rgb8().as_raw());
    }

    #[test]
    fn brightness_shifts_pixels_in_expected_direction() {
        let orig = DynamicImage::ImageRgb8(RgbImage::from_pixel(4, 4, Rgb([100, 100, 100])));
        let brighter = apply_edits(
            &orig,
            &EditParams {
                brightness: 0.4,
                ..Default::default()
            },
        );
        let darker = apply_edits(
            &orig,
            &EditParams {
                brightness: -0.4,
                ..Default::default()
            },
        );

        assert!(brighter.to_rgb8().get_pixel(0, 0).0[0] > 125);
        assert!(darker.to_rgb8().get_pixel(0, 0).0[0] < 75);
        assert_eq!(orig.to_rgb8().get_pixel(0, 0).0[0], 100);
    }

    #[test]
    fn contrast_expands_around_midpoint() {
        let mut img = RgbImage::new(2, 1);
        img.put_pixel(0, 0, Rgb([80, 80, 80]));
        img.put_pixel(1, 0, Rgb([180, 180, 180]));
        let orig = DynamicImage::ImageRgb8(img);

        let out = apply_edits(
            &orig,
            &EditParams {
                contrast: 0.5,
                ..Default::default()
            },
        )
        .to_rgb8();

        assert!(out.get_pixel(0, 0).0[0] < 80);
        assert!(out.get_pixel(1, 0).0[0] > 180);
    }

    #[test]
    fn black_point_and_highlights_deepen_shadows_and_bleach_whites() {
        let mut img = RgbImage::new(2, 1);
        img.put_pixel(0, 0, Rgb([40, 40, 40]));
        img.put_pixel(1, 0, Rgb([235, 235, 235]));
        let orig = DynamicImage::ImageRgb8(img);

        let out = apply_edits(
            &orig,
            &EditParams {
                black_point: 0.30,
                highlights: 0.18,
                ..Default::default()
            },
        )
        .to_rgb8();

        assert!(out.get_pixel(0, 0).0[0] < 20);
        assert_eq!(out.get_pixel(1, 0).0[0], 255);
    }

    #[test]
    fn cool_warmth_neutralizes_reddish_paper_cast() {
        let orig = DynamicImage::ImageRgb8(RgbImage::from_pixel(4, 4, Rgb([220, 210, 200])));
        let cooled = apply_edits(
            &orig,
            &EditParams {
                warmth: -0.15,
                ..Default::default()
            },
        )
        .to_rgb8();
        let p = cooled.get_pixel(0, 0).0;
        assert!(p[0] < 220);
        assert!(p[2] > 200);
    }

    #[test]
    fn zero_color_intensity_produces_grayscale() {
        let orig = DynamicImage::ImageRgb8(RgbImage::from_pixel(4, 4, Rgb([220, 40, 90])));
        let out = apply_edits(
            &orig,
            &EditParams {
                color_intensity: 0.0,
                ..Default::default()
            },
        )
        .to_rgb8();

        let p = out.get_pixel(0, 0).0;
        assert_eq!(p[0], p[1]);
        assert_eq!(p[1], p[2]);
    }

    #[test]
    fn high_color_intensity_deepens_and_saturates_color() {
        let orig = DynamicImage::ImageRgb8(RgbImage::from_pixel(4, 4, Rgb([140, 160, 210])));
        let out = apply_edits(
            &orig,
            &EditParams {
                color_intensity: 1.8,
                ..Default::default()
            },
        )
        .to_rgb8();

        let p = out.get_pixel(0, 0).0;
        let orig_spread = 210 - 140;
        let new_spread = p[2].saturating_sub(p[0]);
        assert!(new_spread > orig_spread);
        assert!(p[0] < 140);
    }

    #[test]
    fn sharpness_increases_edge_difference() {
        let mut img = RgbImage::new(10, 10);
        for y in 0..10 {
            for x in 0..10 {
                let v = if x < 5 { 90 } else { 170 };
                img.put_pixel(x, y, Rgb([v, v, v]));
            }
        }
        let orig = DynamicImage::ImageRgb8(img);
        let sharp = apply_edits(
            &orig,
            &EditParams {
                sharpness: 1.5,
                ..Default::default()
            },
        )
        .to_rgb8();

        let left_edge = sharp.get_pixel(4, 5).0[0];
        let right_edge = sharp.get_pixel(5, 5).0[0];
        assert!(left_edge < 90);
        assert!(right_edge > 170);
    }

    #[test]
    fn enhance_document_whitens_background_and_darkens_washed_out_text() {
        let mut img = RgbImage::from_pixel(40, 40, Rgb([235, 235, 235]));
        for y in 14..26 {
            for x in 14..26 {
                img.put_pixel(x, y, Rgb([155, 155, 155]));
            }
        }
        let orig = DynamicImage::ImageRgb8(img);
        let enhanced = apply_edits(
            &orig,
            &EditParams {
                enhance_document: true,
                ..Default::default()
            },
        )
        .to_rgb8();

        let bg = enhanced.get_pixel(2, 2).0[0];
        let text = enhanced.get_pixel(20, 20).0[0];
        assert_eq!(bg, 255);
        assert!(text < 85, "expected crisp dark text (<85), got {text}");
    }

    #[test]
    fn auto_crop_detects_centered_document_on_white_glass() {
        let mut img = RgbImage::from_pixel(120, 120, Rgb([250, 250, 250]));
        for y in 24..96 {
            for x in 30..90 {
                img.put_pixel(x, y, Rgb([180, 180, 180]));
            }
        }
        let orig = DynamicImage::ImageRgb8(img);
        let crop = auto_crop_document(&orig, 0);

        assert!(crop.left > 0.18 && crop.left < 0.28);
        assert!(crop.right > 0.72 && crop.right < 0.82);
        assert!(crop.top > 0.12 && crop.top < 0.24);
        assert!(crop.bottom > 0.76 && crop.bottom < 0.88);
    }

    #[test]
    fn auto_crop_ignores_scanner_lid_shadow_streak_near_edge() {
        let mut img = RgbImage::from_pixel(200, 200, Rgb([248, 248, 248]));
        // Thin dark scanner-lid edge bar at x = 8..10 separated by white glass gap
        for y in 10..190 {
            for x in 8..10 {
                img.put_pixel(x, y, Rgb([90, 90, 90]));
            }
        }
        // Actual passbook occupying [50..160, 40..170]
        for y in 40..170 {
            for x in 50..160 {
                img.put_pixel(x, y, Rgb([225, 220, 212]));
            }
        }
        let orig = DynamicImage::ImageRgb8(img);
        let crop = auto_crop_document(&orig, 0);

        assert!(
            crop.left > 0.18,
            "expected left crop near 0.23 (ignoring lid bar), got {}",
            crop.left
        );
        assert!(crop.right < 0.86);
    }

    #[test]
    fn auto_crop_handles_document_aligned_to_corner() {
        let mut img = RgbImage::from_pixel(200, 200, Rgb([248, 248, 248]));
        // Document pressed into top-left corner [0..120, 0..110]
        for y in 0..110 {
            for x in 0..120 {
                img.put_pixel(x, y, Rgb([215, 210, 205]));
            }
        }
        let orig = DynamicImage::ImageRgb8(img);
        let crop = auto_crop_document(&orig, 0);

        assert!(crop.left < 0.05);
        assert!(crop.top < 0.05);
        assert!(crop.right > 0.56 && crop.right < 0.68);
        assert!(crop.bottom > 0.50 && crop.bottom < 0.62);
    }

    #[test]
    fn auto_crop_keeps_full_page_when_document_fills_glass() {
        let orig = DynamicImage::ImageRgb8(RgbImage::from_pixel(160, 200, Rgb([230, 230, 230])));
        let crop = auto_crop_document(&orig, 0);
        assert!(crop.is_full());
    }

    #[test]
    fn rotation_and_crop_produce_expected_dimensions() {
        let orig = sample_rgb_image(40, 20);
        let params = EditParams {
            rotation_steps: 1,
            crop: CropRect {
                left: 0.25,
                top: 0.0,
                right: 0.75,
                bottom: 0.5,
            },
            ..Default::default()
        };
        let out = apply_edits(&orig, &params);
        assert_eq!(out.dimensions(), (10, 20));
    }

    #[test]
    fn normal_doc_preset_is_gentler_than_bank_passbook() {
        let bank = EditParams::bank_passbook_preset();
        let normal = EditParams::normal_doc_preset();
        assert_eq!(normal.rotation_steps, 0);
        assert!(normal.contrast > 0.0 && normal.contrast < bank.contrast);
        assert!(normal.black_point > 0.0 && normal.black_point < bank.black_point);
        assert!(normal.sharpness > 0.0 && normal.sharpness < bank.sharpness);
        assert!(normal.color_intensity > 1.0 && normal.color_intensity < bank.color_intensity);
        assert!(normal.brightness < 0.0 && normal.brightness > bank.brightness);
    }

    #[test]
    fn bank_passbook_preset_matches_recommended_values() {
        let p = EditParams::bank_passbook_preset();
        assert!(p.enhance_document);
        assert_eq!(p.rotation_steps, 1);
        assert!(p.contrast > 0.0);
        assert!(p.brightness < 0.0);
        assert!(p.black_point > 0.0);
        assert!(p.highlights > 0.0);
        assert!((p.sharpness - 0.30).abs() < 1e-4);
        assert!((p.warmth - (-0.15)).abs() < 1e-4);
        assert!(p.color_intensity > 1.0);
    }

    #[test]
    fn perspective_warp_rectifies_skewed_trapezoid() {
        // White background with a skewed dark quadrilateral inside
        let mut img = RgbImage::from_pixel(120, 120, Rgb([255, 255, 255]));
        // Fill region inside quad roughly [20..100, 15..105]
        for y in 20..100 {
            for x in 20..100 {
                img.put_pixel(x, y, Rgb([30, 40, 50]));
            }
        }
        let orig = DynamicImage::ImageRgb8(img);
        let quad = PerspectiveQuad {
            tl: Point2::new(0.25, 0.25),
            tr: Point2::new(0.75, 0.25),
            br: Point2::new(0.75, 0.75),
            bl: Point2::new(0.25, 0.75),
        };
        let warped = warp_perspective(&orig, quad);
        assert!(warped.is_some());
        if let Some(w) = warped {
            let rgb = w.to_rgb8();
            let center = rgb.get_pixel(rgb.width() / 2, rgb.height() / 2).0;
            assert!(center[0] < 60 && center[1] < 60);
        }
    }

    #[test]
    fn rgba_input_is_handled_cleanly() {
        let mut rgba = image::RgbaImage::new(8, 8);
        rgba.put_pixel(0, 0, Rgba([100, 150, 200, 255]));
        let orig = DynamicImage::ImageRgba8(rgba);
        let out = apply_edits(
            &orig,
            &EditParams {
                brightness: 0.1,
                ..Default::default()
            },
        );
        assert_eq!(out.dimensions(), (8, 8));
    }
}
