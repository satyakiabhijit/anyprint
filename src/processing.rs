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

/// Automatically detects the document bounds against a flatbed scanner background, ignoring
/// scanner lid shading gradients, bezel shadow streaks, and isolated dust specks while
/// preserving full document margins.
pub fn auto_crop_document(source: &DynamicImage, rotation_steps: u8) -> CropRect {
    let rotated = match rotation_steps % 4 {
        1 => source.rotate90(),
        2 => source.rotate180(),
        3 => source.rotate270(),
        _ => source.clone(),
    };

    let small = make_preview_proxy(&rotated, 384).to_rgb8();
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

    let len = (w * h) as usize;
    let mut luma = vec![0i16; len];
    let mut smooth_r = vec![0i16; len];
    let mut smooth_g = vec![0i16; len];
    let mut smooth_b = vec![0i16; len];

    for y in 0..h {
        for x in 0..w {
            let p = small.get_pixel(x, y).0;
            let idx = (y * w + x) as usize;
            luma[idx] =
                (0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2]))
                    .round() as i16;
            smooth_r[idx] = i16::from(p[0]);
            smooth_g[idx] = i16::from(p[1]);
            smooth_b[idx] = i16::from(p[2]);
        }
    }

    // Light 3x3 average on RGB suppresses single-pixel scanner grain.
    for y in 1..(h - 1) {
        for x in 1..(w - 1) {
            let mut sr = 0i32;
            let mut sg = 0i32;
            let mut sb = 0i32;
            for dy in -1..=1_i32 {
                for dx in -1..=1_i32 {
                    let ny = (y as i32 + dy) as u32;
                    let nx = (x as i32 + dx) as u32;
                    let p = small.get_pixel(nx, ny).0;
                    sr += i32::from(p[0]);
                    sg += i32::from(p[1]);
                    sb += i32::from(p[2]);
                }
            }
            let idx = (y * w + x) as usize;
            smooth_r[idx] = (sr / 9) as i16;
            smooth_g[idx] = (sg / 9) as i16;
            smooth_b[idx] = (sb / 9) as i16;
        }
    }

    // Build an 8x8 coarse background surface of the scanner glass to handle uneven lid lighting.
    let bg_grid =
        estimate_glass_background_grid(w, &smooth_r, &smooth_g, &smooth_b, &luma, x0, y0, x1, y1);

    let inner_w = (x1 - x0) as f32;
    let inner_h = (y1 - y0) as f32;
    let mut raw_fg = vec![0u8; len];
    let wu = w as usize;

    for y in (y0 + 1)..(y1 - 1) {
        let fy = ((y - y0) as f32 / inner_h) * (BG_GRID_N as f32) - 0.5;
        let gy0 = (fy.floor() as isize).clamp(0, BG_GRID_N as isize - 1) as usize;
        let gy1 = (gy0 + 1).min(BG_GRID_N - 1);
        let wy = (fy - gy0 as f32).clamp(0.0, 1.0);

        for x in (x0 + 1)..(x1 - 1) {
            let fx = ((x - x0) as f32 / inner_w) * (BG_GRID_N as f32) - 0.5;
            let gx0 = (fx.floor() as isize).clamp(0, BG_GRID_N as isize - 1) as usize;
            let gx1 = (gx0 + 1).min(BG_GRID_N - 1);
            let wx = (fx - gx0 as f32).clamp(0.0, 1.0);

            let c00 = bg_grid[gy0 * BG_GRID_N + gx0];
            let c10 = bg_grid[gy0 * BG_GRID_N + gx1];
            let c01 = bg_grid[gy1 * BG_GRID_N + gx0];
            let c11 = bg_grid[gy1 * BG_GRID_N + gx1];

            let bg_r = bilerp_i16(c00.0, c10.0, c01.0, c11.0, wx, wy);
            let bg_g = bilerp_i16(c00.1, c10.1, c01.1, c11.1, wx, wy);
            let bg_b = bilerp_i16(c00.2, c10.2, c01.2, c11.2, wx, wy);
            let bg_chroma = bg_r.max(bg_g).max(bg_b) - bg_r.min(bg_g).min(bg_b);

            let idx = (y * w + x) as usize;
            let pr = smooth_r[idx];
            let pg = smooth_g[idx];
            let pb = smooth_b[idx];
            let color_dist = (pr - bg_r).abs() + (pg - bg_g).abs() + (pb - bg_b).abs();
            let p_chroma = pr.max(pg).max(pb) - pr.min(pg).min(pb);
            let chroma_diff = (p_chroma - bg_chroma).abs();

            // Sobel gradient on raw luma detects thin white-on-white card borders.
            let l_tl = luma[idx - wu - 1];
            let l_tm = luma[idx - wu];
            let l_tr = luma[idx - wu + 1];
            let l_ml = luma[idx - 1];
            let l_mr = luma[idx + 1];
            let l_bl = luma[idx + wu - 1];
            let l_bm = luma[idx + wu];
            let l_br = luma[idx + wu + 1];
            let sx = (-l_tl + l_tr - 2 * l_ml + 2 * l_mr - l_bl + l_br).abs() / 4;
            let sy = (-l_tl - 2 * l_tm - l_tr + l_bl + 2 * l_bm + l_br).abs() / 4;
            let sobel = sx + sy;

            if color_dist > 34 || chroma_diff > 16 || sobel > 18 {
                raw_fg[idx] = 1;
            }
        }
    }

    // Remove isolated dust specks (require at least 3 active pixels in a 3x3 neighborhood).
    let mut clean_fg = vec![0u8; len];
    for y in (y0 + 1)..(y1 - 1) {
        for x in (x0 + 1)..(x1 - 1) {
            let idx = (y * w + x) as usize;
            if raw_fg[idx] == 0 {
                continue;
            }
            let count = raw_fg[idx - wu - 1]
                + raw_fg[idx - wu]
                + raw_fg[idx - wu + 1]
                + raw_fg[idx - 1]
                + raw_fg[idx]
                + raw_fg[idx + 1]
                + raw_fg[idx + wu - 1]
                + raw_fg[idx + wu]
                + raw_fg[idx + wu + 1];
            if count >= 3 {
                clean_fg[idx] = 1;
            }
        }
    }

    // Dilate slightly to group nearby text/lines/borders into coherent regions.
    let rx = (w / 60).clamp(3, 6) as i32;
    let ry = (h / 60).clamp(3, 6) as i32;
    let mut horiz = vec![0u8; len];
    for y in y0..y1 {
        let row_off = (y * w) as usize;
        for x in x0..x1 {
            let a = (x as i32 - rx).max(x0 as i32) as u32;
            let b = (x as i32 + rx).min(x1 as i32 - 1) as u32;
            let mut active = 0u8;
            for xx in a..=b {
                if clean_fg[row_off + xx as usize] != 0 {
                    active = 1;
                    break;
                }
            }
            horiz[row_off + x as usize] = active;
        }
    }
    let mut dilated = vec![0u8; len];
    for y in y0..y1 {
        let a = (y as i32 - ry).max(y0 as i32) as u32;
        let b = (y as i32 + ry).min(y1 as i32 - 1) as u32;
        for x in x0..x1 {
            let mut active = 0u8;
            for yy in a..=b {
                if horiz[(yy * w + x) as usize] != 0 {
                    active = 1;
                    break;
                }
            }
            dilated[(y * w + x) as usize] = active;
        }
    }

    // Connected components over the dilated foreground, keeping tight bounds of `clean_fg`.
    #[derive(Clone, Copy)]
    struct Component {
        min_x: u32,
        min_y: u32,
        max_x: u32,
        max_y: u32,
        raw_pixels: u32,
    }

    let mut visited = vec![0u8; len];
    let mut queue = Vec::new();
    let mut comps: Vec<Component> = Vec::new();

    for sy in y0..y1 {
        for sx in x0..x1 {
            let start_idx = (sy * w + sx) as usize;
            if dilated[start_idx] == 0 || visited[start_idx] != 0 {
                continue;
            }
            visited[start_idx] = 1;
            queue.clear();
            queue.push((sx, sy));

            let mut comp = Component {
                min_x: u32::MAX,
                min_y: u32::MAX,
                max_x: 0,
                max_y: 0,
                raw_pixels: 0,
            };

            let mut q_head = 0usize;
            while q_head < queue.len() {
                let (cx, cy) = queue[q_head];
                q_head += 1;
                let cidx = (cy * w + cx) as usize;
                if clean_fg[cidx] != 0 {
                    comp.raw_pixels += 1;
                    comp.min_x = comp.min_x.min(cx);
                    comp.min_y = comp.min_y.min(cy);
                    comp.max_x = comp.max_x.max(cx);
                    comp.max_y = comp.max_y.max(cy);
                }

                let nx0 = cx.saturating_sub(1).max(x0);
                let nx1 = (cx + 1).min(x1 - 1);
                let ny0 = cy.saturating_sub(1).max(y0);
                let ny1 = (cy + 1).min(y1 - 1);
                for ny in ny0..=ny1 {
                    for nx in nx0..=nx1 {
                        let nidx = (ny * w + nx) as usize;
                        if dilated[nidx] != 0 && visited[nidx] == 0 {
                            visited[nidx] = 1;
                            queue.push((nx, ny));
                        }
                    }
                }
            }

            if comp.raw_pixels > 0 {
                comps.push(comp);
            }
        }
    }

    let Some(max_raw) = comps.iter().map(|c| c.raw_pixels).max() else {
        return CropRect::default();
    };
    let min_dust_pixels = (w * h / 1200).max(16);
    if max_raw < min_dust_pixels {
        return CropRect::default();
    }

    let edge_band_x = ((w as f32 * 0.05).round() as u32).max(4);
    let edge_band_y = ((h as f32 * 0.05).round() as u32).max(4);
    let thin_w = ((w as f32 * 0.04).round() as u32).max(3);
    let thin_h = ((h as f32 * 0.04).round() as u32).max(3);

    let mut l = u32::MAX;
    let mut t = u32::MAX;
    let mut r = 0u32;
    let mut b = 0u32;
    let mut kept = 0usize;

    for comp in &comps {
        if comp.raw_pixels < min_dust_pixels || comp.raw_pixels.saturating_mul(25) < max_raw {
            continue;
        }
        let cw = comp.max_x.saturating_sub(comp.min_x) + 1;
        let ch = comp.max_y.saturating_sub(comp.min_y) + 1;
        let hugs_edge_x =
            (comp.min_x <= x0 + edge_band_x || comp.max_x + edge_band_x >= x1) && cw <= thin_w;
        let hugs_edge_y =
            (comp.min_y <= y0 + edge_band_y || comp.max_y + edge_band_y >= y1) && ch <= thin_h;
        if (hugs_edge_x || hugs_edge_y) && comp.raw_pixels.saturating_mul(5) < max_raw {
            continue;
        }

        l = l.min(comp.min_x);
        t = t.min(comp.min_y);
        r = r.max(comp.max_x);
        b = b.max(comp.max_y);
        kept += 1;
    }

    if kept == 0 || r <= l + 14 || b <= t + 14 {
        return CropRect::default();
    }

    // Snap flush edges back to 0.0 / 1.0 when a document touches the excluded bezel border,
    // otherwise apply a tight 1.2% safety pad around the detected document bounds.
    let pad = 0.012_f32;
    let left = if l <= x0 + 2 {
        0.0
    } else {
        (l as f32 / w as f32) - pad
    };
    let top = if t <= y0 + 2 {
        0.0
    } else {
        (t as f32 / h as f32) - pad
    };
    let right = if r + 3 >= x1 {
        1.0
    } else {
        ((r + 1) as f32 / w as f32) + pad
    };
    let bottom = if b + 3 >= y1 {
        1.0
    } else {
        ((b + 1) as f32 / h as f32) + pad
    };

    let crop = CropRect {
        left,
        top,
        right,
        bottom,
    }
    .sanitized();

    // If the document already fills >= 93% of both axes, keep full frame cleanly.
    if (crop.right - crop.left) >= 0.93 && (crop.bottom - crop.top) >= 0.93 {
        return CropRect::default();
    }

    crop
}

const BG_GRID_N: usize = 8;

#[allow(clippy::too_many_arguments)]
fn estimate_glass_background_grid(
    w: u32,
    smooth_r: &[i16],
    smooth_g: &[i16],
    smooth_b: &[i16],
    luma: &[i16],
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
) -> Vec<(i16, i16, i16)> {
    #[derive(Clone, Copy)]
    struct CellStat {
        luma: i16,
        range: i16,
        chroma: i16,
        rgb: (i16, i16, i16),
    }

    let mut stats: Vec<CellStat> = Vec::with_capacity(BG_GRID_N * BG_GRID_N);
    let iw = x1 - x0;
    let ih = y1 - y0;

    for gy in 0..BG_GRID_N {
        let cy0 = y0 + (gy as u32 * ih) / BG_GRID_N as u32;
        let cy1 = y0 + ((gy + 1) as u32 * ih) / BG_GRID_N as u32;
        for gx in 0..BG_GRID_N {
            let cx0 = x0 + (gx as u32 * iw) / BG_GRID_N as u32;
            let cx1 = x0 + ((gx + 1) as u32 * iw) / BG_GRID_N as u32;

            let mut ls = Vec::new();
            let mut rs = Vec::new();
            let mut gs = Vec::new();
            let mut bs = Vec::new();
            for y in cy0..cy1 {
                for x in cx0..cx1 {
                    let idx = (y * w + x) as usize;
                    ls.push(luma[idx]);
                    rs.push(smooth_r[idx]);
                    gs.push(smooth_g[idx]);
                    bs.push(smooth_b[idx]);
                }
            }

            if ls.is_empty() {
                stats.push(CellStat {
                    luma: 248,
                    range: 255,
                    chroma: 255,
                    rgb: (248, 248, 248),
                });
                continue;
            }

            ls.sort_unstable();
            rs.sort_unstable();
            gs.sort_unstable();
            bs.sort_unstable();
            let n = ls.len();
            let p15 = ls[n * 15 / 100];
            let p85 = ls[(n * 85 / 100).min(n - 1)];
            let mid = n / 2;
            let rgb = (rs[mid], gs[mid], bs[mid]);
            let chroma = rgb.0.max(rgb.1).max(rgb.2) - rgb.0.min(rgb.1).min(rgb.2);
            stats.push(CellStat {
                luma: ls[mid],
                range: p85 - p15,
                chroma,
                rgb,
            });
        }
    }

    let mut flat: Vec<CellStat> = stats
        .iter()
        .copied()
        .filter(|s| s.range <= 18 && s.chroma <= 22)
        .collect();
    flat.sort_by_key(|s| s.luma);

    let global = if !flat.is_empty() {
        flat[(flat.len() * 4) / 5]
    } else {
        let mut by_luma = stats.clone();
        by_luma.sort_by_key(|s| s.luma);
        by_luma
            .get((by_luma.len() * 4) / 5)
            .copied()
            .unwrap_or(CellStat {
                luma: 248,
                range: 0,
                chroma: 0,
                rgb: (248, 248, 248),
            })
    };

    let mut valid = [false; BG_GRID_N * BG_GRID_N];
    let mut grid = vec![global.rgb; BG_GRID_N * BG_GRID_N];
    for (i, s) in stats.iter().enumerate() {
        if s.range <= 18 && s.chroma <= 22 && (s.luma - global.luma).abs() <= 22 {
            valid[i] = true;
            grid[i] = s.rgb;
        }
    }

    // Interpolate background values for cells covered by the document from valid glass cells.
    if valid.iter().any(|&v| v) {
        let raw_grid = grid.clone();
        for gy in 0..BG_GRID_N {
            for gx in 0..BG_GRID_N {
                let idx = gy * BG_GRID_N + gx;
                if valid[idx] {
                    continue;
                }
                let mut wr = 0.0_f32;
                let mut wg = 0.0_f32;
                let mut wb = 0.0_f32;
                let mut wsum = 0.0_f32;
                for ny in 0..BG_GRID_N {
                    for nx in 0..BG_GRID_N {
                        let nidx = ny * BG_GRID_N + nx;
                        if !valid[nidx] {
                            continue;
                        }
                        let dx = gx as f32 - nx as f32;
                        let dy = gy as f32 - ny as f32;
                        let weight = 1.0 / (dx * dx + dy * dy + 0.5);
                        wr += f32::from(raw_grid[nidx].0) * weight;
                        wg += f32::from(raw_grid[nidx].1) * weight;
                        wb += f32::from(raw_grid[nidx].2) * weight;
                        wsum += weight;
                    }
                }
                if wsum > 0.0 {
                    grid[idx] = (
                        (wr / wsum).round() as i16,
                        (wg / wsum).round() as i16,
                        (wb / wsum).round() as i16,
                    );
                }
            }
        }
    }

    grid
}

fn bilerp_i16(c00: i16, c10: i16, c01: i16, c11: i16, wx: f32, wy: f32) -> i16 {
    let top = f32::from(c00) * (1.0 - wx) + f32::from(c10) * wx;
    let bot = f32::from(c01) * (1.0 - wx) + f32::from(c11) * wx;
    (top * (1.0 - wy) + bot * wy).round() as i16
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

/// Physical size option when arranging front & back ID cards (PAN / Voter / DL) on A4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdCardSize {
    Standard,
    Large,
}

/// Page orientation option when arranging long Aadhaar strips column-wise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AadhaarOrientation {
    Auto,
    Portrait,
    Landscape,
}

/// Multi-side photocopy layout preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TwoSidePreset {
    IdCardTopMiddle {
        size: IdCardSize,
        auto_landscape: bool,
    },
    AadhaarColumns {
        orientation: AadhaarOrientation,
    },
}

/// Options controlling how 1 or 2 scanned sides are cropped, enhanced, and composed onto A4.
#[derive(Debug, Clone, Copy)]
pub struct TwoSideComposeOptions {
    pub preset: TwoSidePreset,
    pub auto_crop: bool,
    pub enhance: bool,
    pub side1_rotation_steps: u8,
    pub side2_rotation_steps: u8,
}

const A4_300_W: u32 = 2480;
const A4_300_H: u32 = 3508;

/// Prepares a single scanned side (rotation, auto-crop, optional enhancement, and optional
/// landscape orientation) before placing it onto a combined A4 layout.
fn prepare_preset_side(
    source: &DynamicImage,
    rotation_steps: u8,
    auto_crop: bool,
    enhance: bool,
    force_landscape: bool,
) -> RgbImage {
    let crop = if auto_crop {
        auto_crop_document(source, rotation_steps)
    } else {
        CropRect::default()
    };

    let mut params = if enhance {
        EditParams::normal_doc_preset()
    } else {
        EditParams::default()
    };
    params.rotation_steps = rotation_steps % 4;
    params.crop = crop;

    let mut processed = apply_edits(source, &params);
    if force_landscape && processed.height() > processed.width() {
        processed = processed.rotate90();
    }
    processed.to_rgb8()
}

fn fit_rgb_into(img: &RgbImage, max_w: u32, max_h: u32) -> RgbImage {
    let (sw, sh) = img.dimensions();
    if sw == 0 || sh == 0 || max_w == 0 || max_h == 0 {
        return img.clone();
    }
    let scale = (max_w as f32 / sw as f32).min(max_h as f32 / sh as f32);
    let tw = ((sw as f32 * scale).round() as u32).max(1);
    let th = ((sh as f32 * scale).round() as u32).max(1);
    if tw == sw && th == sh {
        return img.clone();
    }
    DynamicImage::ImageRgb8(img.clone())
        .resize_exact(tw, th, FilterType::Lanczos3)
        .to_rgb8()
}

fn blit_rgb(canvas: &mut RgbImage, src: &RgbImage, dst_x: u32, dst_y: u32) {
    let (cw, ch) = canvas.dimensions();
    let (sw, sh) = src.dimensions();
    for y in 0..sh {
        let dy = dst_y + y;
        if dy >= ch {
            break;
        }
        for x in 0..sw {
            let dx = dst_x + x;
            if dx >= cw {
                break;
            }
            canvas.put_pixel(dx, dy, *src.get_pixel(x, y));
        }
    }
}

/// Composes 1 or 2 scanned sides onto a crisp 300 DPI white A4 page according to the chosen
/// ID card (top + middle) or Big Aadhaar (column-wise) layout preset.
pub fn compose_two_sided_page(
    side1: &DynamicImage,
    side2: Option<&DynamicImage>,
    opts: TwoSideComposeOptions,
) -> DynamicImage {
    match opts.preset {
        TwoSidePreset::IdCardTopMiddle {
            size,
            auto_landscape,
        } => {
            let s1 = prepare_preset_side(
                side1,
                opts.side1_rotation_steps,
                opts.auto_crop,
                opts.enhance,
                auto_landscape,
            );
            let s2 = side2.map(|img| {
                prepare_preset_side(
                    img,
                    opts.side2_rotation_steps,
                    opts.auto_crop,
                    opts.enhance,
                    auto_landscape,
                )
            });

            let mut canvas = RgbImage::from_pixel(A4_300_W, A4_300_H, Rgb([255, 255, 255]));
            let (slot_w_frac, slot_h_frac) = match size {
                IdCardSize::Standard => (0.50_f32, 0.28_f32),
                IdCardSize::Large => (0.68_f32, 0.34_f32),
            };
            let max_w = (A4_300_W as f32 * slot_w_frac).round() as u32;
            let max_h = (A4_300_H as f32 * slot_h_frac).round() as u32;

            let fitted1 = fit_rgb_into(&s1, max_w, max_h);
            let top_y = (A4_300_H as f32 * 0.06).round() as u32;
            let x1 = (A4_300_W.saturating_sub(fitted1.width())) / 2;
            blit_rgb(&mut canvas, &fitted1, x1, top_y);

            if let Some(s2_img) = s2 {
                let fitted2 = fit_rgb_into(&s2_img, max_w, max_h);
                let gap = (A4_300_H as f32 * 0.055).round() as u32;
                let mid_y = (top_y + fitted1.height() + gap)
                    .min(A4_300_H.saturating_sub(fitted2.height() + 60));
                let x2 = (A4_300_W.saturating_sub(fitted2.width())) / 2;
                blit_rgb(&mut canvas, &fitted2, x2, mid_y);
            }

            DynamicImage::ImageRgb8(canvas)
        }
        TwoSidePreset::AadhaarColumns { orientation } => {
            let s1 = prepare_preset_side(
                side1,
                opts.side1_rotation_steps,
                opts.auto_crop,
                opts.enhance,
                false,
            );
            let s2 = side2.map(|img| {
                prepare_preset_side(
                    img,
                    opts.side2_rotation_steps,
                    opts.auto_crop,
                    opts.enhance,
                    false,
                )
            });

            let use_landscape = match orientation {
                AadhaarOrientation::Portrait => false,
                AadhaarOrientation::Landscape => true,
                AadhaarOrientation::Auto => {
                    let s1_wide = s1.width() as f32 > s1.height() as f32 * 1.15;
                    let s2_wide = s2
                        .as_ref()
                        .is_none_or(|b| b.width() as f32 > b.height() as f32 * 1.15);
                    s1_wide && s2_wide
                }
            };

            let (cw, ch) = if use_landscape {
                (A4_300_H, A4_300_W)
            } else {
                (A4_300_W, A4_300_H)
            };

            let mut canvas = RgbImage::from_pixel(cw, ch, Rgb([255, 255, 255]));
            let margin_x = (cw as f32 * 0.05).round() as u32;
            let margin_y = (ch as f32 * 0.05).round() as u32;
            let col_gap = (cw as f32 * 0.04).round() as u32;
            let col_w = (cw.saturating_sub(2 * margin_x + col_gap)) / 2;
            let col_h = ch.saturating_sub(2 * margin_y);

            let fitted1 = fit_rgb_into(&s1, col_w, col_h);
            let x1 = margin_x + (col_w.saturating_sub(fitted1.width())) / 2;
            blit_rgb(&mut canvas, &fitted1, x1, margin_y);

            if let Some(s2_img) = s2 {
                let fitted2 = fit_rgb_into(&s2_img, col_w, col_h);
                let col2_start = margin_x + col_w + col_gap;
                let x2 = col2_start + (col_w.saturating_sub(fitted2.width())) / 2;
                blit_rgb(&mut canvas, &fitted2, x2, margin_y);
            }

            DynamicImage::ImageRgb8(canvas)
        }
    }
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
    fn auto_crop_detects_small_id_card_on_uneven_glass_with_dust() {
        let (w, h) = (240u32, 340u32);
        let mut img = RgbImage::new(w, h);
        // Simulate uneven scanner lid shading (255 at top-right sloping to 238 at bottom-left)
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = 1.0 - (y as f32 / h as f32);
                let v = (238.0 + 17.0 * (0.5 * fx + 0.5 * fy)).round() as u8;
                img.put_pixel(x, y, Rgb([v, v, v]));
            }
        }
        // Scatter small 2x2 dust specks on empty bottom-left glass
        for &(dx, dy) in &[(40u32, 260u32), (95, 295), (150, 250), (30, 180)] {
            for y in dy..dy + 2 {
                for x in dx..dx + 2 {
                    img.put_pixel(x, y, Rgb([140, 140, 140]));
                }
            }
        }
        // Place a laminated ID card in top-right [115..225, 22..162]
        for y in 22..162 {
            for x in 115..225 {
                let is_rim = !(120..220).contains(&x) || !(27..157).contains(&y);
                if is_rim {
                    img.put_pixel(x, y, Rgb([218, 220, 219]));
                } else {
                    img.put_pixel(x, y, Rgb([150, 180, 205]));
                }
            }
        }

        let orig = DynamicImage::ImageRgb8(img);
        let crop = auto_crop_document(&orig, 0);

        assert!(
            crop.left > 0.42 && crop.left < 0.52,
            "expected left crop tight around ID card (~0.47), got {}",
            crop.left
        );
        assert!(
            crop.right > 0.90,
            "expected right crop around ~0.95, got {}",
            crop.right
        );
        assert!(
            crop.top < 0.10,
            "expected top crop near ~0.05, got {}",
            crop.top
        );
        assert!(
            crop.bottom < 0.53 && crop.bottom > 0.44,
            "expected bottom crop tight around ID card (~0.49), got {}",
            crop.bottom
        );
    }

    #[test]
    fn auto_crop_includes_multi_block_document_with_white_gaps() {
        let mut img = RgbImage::from_pixel(200, 280, Rgb([250, 250, 250]));
        // Header block [40..160, 30..65]
        for y in 30..65 {
            for x in 40..160 {
                img.put_pixel(x, y, Rgb([195, 195, 195]));
            }
        }
        // Main body block [40..160, 95..210] separated by white margin
        for y in 95..210 {
            for x in 40..160 {
                img.put_pixel(x, y, Rgb([195, 195, 195]));
            }
        }
        let orig = DynamicImage::ImageRgb8(img);
        let crop = auto_crop_document(&orig, 0);

        assert!(crop.top < 0.13, "header should be kept, top={}", crop.top);
        assert!(
            crop.bottom > 0.72 && crop.bottom < 0.82,
            "body bottom should be kept, bottom={}",
            crop.bottom
        );
        assert!(crop.left > 0.15 && crop.left < 0.24);
        assert!(crop.right > 0.76 && crop.right < 0.85);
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

    #[test]
    fn id_card_top_middle_stacks_vertically_on_a4() {
        let mut front = RgbImage::from_pixel(240, 340, Rgb([252, 252, 252]));
        // Vertical card on glass (100x150) — auto_landscape should rotate it horizontal
        for y in 40..190 {
            for x in 70..170 {
                front.put_pixel(x, y, Rgb([30, 80, 160]));
            }
        }
        let mut back = RgbImage::from_pixel(240, 340, Rgb([252, 252, 252]));
        for y in 80..180 {
            for x in 45..195 {
                back.put_pixel(x, y, Rgb([180, 60, 40]));
            }
        }

        let composed = compose_two_sided_page(
            &DynamicImage::ImageRgb8(front),
            Some(&DynamicImage::ImageRgb8(back)),
            TwoSideComposeOptions {
                preset: TwoSidePreset::IdCardTopMiddle {
                    size: IdCardSize::Standard,
                    auto_landscape: true,
                },
                auto_crop: true,
                enhance: false,
                side1_rotation_steps: 0,
                side2_rotation_steps: 0,
            },
        );
        assert_eq!(composed.dimensions(), (A4_300_W, A4_300_H));
        let rgb = composed.to_rgb8();

        // Top slot should hold blue front card; middle slot should hold red/orange back card;
        // bottom area should remain clean white paper.
        let top_px = rgb.get_pixel(A4_300_W / 2, 550).0;
        let mid_px = rgb.get_pixel(A4_300_W / 2, 1450).0;
        let bot_px = rgb.get_pixel(A4_300_W / 2, 3100).0;
        assert!(
            top_px[2] > top_px[0] + 40,
            "expected blue front at top: {top_px:?}"
        );
        assert!(
            mid_px[0] > mid_px[2] + 40,
            "expected red back in middle: {mid_px:?}"
        );
        assert_eq!(bot_px, [255, 255, 255]);
    }

    #[test]
    fn aadhaar_columns_places_sides_side_by_side() {
        let mut left_strip = RgbImage::from_pixel(240, 340, Rgb([252, 252, 252]));
        for y in 30..290 {
            for x in 60..160 {
                left_strip.put_pixel(x, y, Rgb([40, 120, 90]));
            }
        }
        let mut right_strip = RgbImage::from_pixel(240, 340, Rgb([252, 252, 252]));
        for y in 30..290 {
            for x in 60..160 {
                right_strip.put_pixel(x, y, Rgb([130, 50, 140]));
            }
        }

        let composed = compose_two_sided_page(
            &DynamicImage::ImageRgb8(left_strip),
            Some(&DynamicImage::ImageRgb8(right_strip)),
            TwoSideComposeOptions {
                preset: TwoSidePreset::AadhaarColumns {
                    orientation: AadhaarOrientation::Portrait,
                },
                auto_crop: true,
                enhance: false,
                side1_rotation_steps: 0,
                side2_rotation_steps: 0,
            },
        );
        assert_eq!(composed.dimensions(), (A4_300_W, A4_300_H));
        let rgb = composed.to_rgb8();

        let left_px = rgb.get_pixel(A4_300_W / 4, 800).0;
        let center_gap = rgb.get_pixel(A4_300_W / 2, 800).0;
        let right_px = rgb.get_pixel((A4_300_W * 3) / 4, 800).0;
        assert!(
            left_px[1] > left_px[0] + 30,
            "left column color: {left_px:?}"
        );
        assert_eq!(center_gap, [255, 255, 255]);
        assert!(
            right_px[0] > right_px[1] + 30,
            "right column color: {right_px:?}"
        );
    }
}
