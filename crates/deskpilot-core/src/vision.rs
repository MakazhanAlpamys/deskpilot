//! Pure image helpers: scaling, PNG encoding, screen diff, set-of-marks overlay.
//! No OS calls here, so everything is unit-tested.

use ab_glyph::{FontVec, PxScale};
use base64::Engine;
use image::{GrayImage, Rgba, RgbaImage, imageops::FilterType};
use imageproc::drawing::{draw_filled_rect_mut, draw_hollow_rect_mut, draw_text_mut};
use imageproc::rect::Rect;

use crate::types::Element;

/// Longest screenshot edge sent to a model. 1280 keeps one screenshot near
/// 46x26 = 1196 visual tokens (28 px patches) and well under the 2576 px API limit.
pub const MAX_EDGE: u32 = 1280;

/// Scale factor that fits (w, h) into MAX_EDGE (never upscales).
pub fn fit_scale(w: u32, h: u32, max_edge: u32) -> f64 {
    let long = w.max(h).max(1) as f64;
    (max_edge as f64 / long).min(1.0)
}

pub fn downscale(img: &RgbaImage, scale: f64) -> RgbaImage {
    if (scale - 1.0).abs() < 1e-6 {
        return img.clone();
    }
    let w = ((img.width() as f64) * scale).round().max(1.0) as u32;
    let h = ((img.height() as f64) * scale).round().max(1.0) as u32;
    // `thumbnail` is a fast area-averaging resize: ~5x faster than Triangle, still readable text.
    image::imageops::thumbnail(img, w, h)
}

/// Resize to an exact size (fast area-averaging); no-op when already that size.
pub fn resize_to(img: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    if img.width() == w && img.height() == h {
        return img.clone();
    }
    if w <= img.width() && h <= img.height() {
        image::imageops::thumbnail(img, w.max(1), h.max(1))
    } else {
        image::imageops::resize(img, w.max(1), h.max(1), FilterType::Triangle)
    }
}

/// Visual tokens Claude bills for an image: ceil(w/28) * ceil(h/28).
pub fn visual_tokens(w: u32, h: u32) -> u32 {
    w.div_ceil(28) * h.div_ceil(28)
}

pub fn png_b64(img: &RgbaImage) -> anyhow::Result<String> {
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(buf.into_inner()))
}

/// Small grayscale thumbnail used for change detection (fast to compare).
pub fn thumb(img: &RgbaImage) -> GrayImage {
    let w = (img.width() / 4).max(1);
    let h = (img.height() / 4).max(1);
    let small = image::imageops::resize(img, w, h, FilterType::Nearest);
    image::DynamicImage::ImageRgba8(small).to_luma8()
}

/// Result of comparing two thumbnails.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Diff {
    pub ratio: f32,
    /// x, y, w, h in thumbnail pixels.
    pub bbox: Option<[u32; 4]>,
}

/// Compare two thumbnails; a pixel counts as changed when luma differs by > 24.
pub fn diff(a: &GrayImage, b: &GrayImage) -> Diff {
    if a.dimensions() != b.dimensions() {
        return Diff {
            ratio: 1.0,
            bbox: Some([0, 0, b.width(), b.height()]),
        };
    }
    let (w, h) = a.dimensions();
    let (mut minx, mut miny, mut maxx, mut maxy) = (u32::MAX, u32::MAX, 0, 0);
    let mut changed = 0u64;
    for y in 0..h {
        for x in 0..w {
            let pa = a.get_pixel(x, y)[0] as i16;
            let pb = b.get_pixel(x, y)[0] as i16;
            if (pa - pb).abs() > 24 {
                changed += 1;
                minx = minx.min(x);
                miny = miny.min(y);
                maxx = maxx.max(x);
                maxy = maxy.max(y);
            }
        }
    }
    let total = (w as u64 * h as u64).max(1);
    let bbox = (changed > 0).then(|| [minx, miny, maxx - minx + 1, maxy - miny + 1]);
    Diff {
        ratio: changed as f32 / total as f32,
        bbox,
    }
}

/// Load a system font for mark labels. Returns None if none is found
/// (marks are then drawn without numbers).
pub fn load_font() -> Option<FontVec> {
    let candidates = [
        r"C:\Windows\Fonts\segoeuib.ttf",
        r"C:\Windows\Fonts\arialbd.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ];
    candidates.iter().find_map(|p| {
        std::fs::read(p)
            .ok()
            .and_then(|b| FontVec::try_from_vec(b).ok())
    })
}

const PALETTE: [[u8; 3]; 6] = [
    [230, 25, 75],
    [0, 130, 200],
    [60, 180, 75],
    [245, 130, 48],
    [145, 30, 180],
    [0, 128, 128],
];

/// Draw numbered boxes for each element (set-of-marks). Rects are screenshot px.
pub fn draw_marks(img: &mut RgbaImage, elements: &[Element], font: Option<&FontVec>) {
    let (iw, ih) = (img.width() as i32, img.height() as i32);
    for e in elements {
        let [x, y, w, h] = e.rect;
        if w < 2 || h < 2 || x >= iw || y >= ih || x + w <= 0 || y + h <= 0 {
            continue;
        }
        let c = PALETTE[e.id as usize % PALETTE.len()];
        let color = Rgba([c[0], c[1], c[2], 255]);
        draw_hollow_rect_mut(img, Rect::at(x, y).of_size(w as u32, h as u32), color);
        if let Some(font) = font {
            let label = e.id.to_string();
            let lw = 7 * label.len() as i32 + 4;
            let lx = x.clamp(0, (iw - lw).max(0));
            let ly = (y - 13).clamp(0, (ih - 13).max(0));
            draw_filled_rect_mut(img, Rect::at(lx, ly).of_size(lw as u32, 13), color);
            draw_text_mut(
                img,
                Rgba([255, 255, 255, 255]),
                lx + 2,
                ly,
                PxScale::from(13.0),
                font,
                &label,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_fits_long_edge() {
        assert!((fit_scale(2560, 1440, 1280) - 0.5).abs() < 1e-9);
        assert_eq!(fit_scale(800, 600, 1280), 1.0);
        let s = fit_scale(1920, 1080, 1280);
        assert_eq!((1920.0 * s).round() as u32, 1280);
    }

    #[test]
    fn tokens_match_api_formula() {
        assert_eq!(visual_tokens(1280, 720), 46 * 26);
        assert_eq!(visual_tokens(28, 28), 1);
        assert_eq!(visual_tokens(29, 28), 2);
    }

    #[test]
    fn diff_detects_region() {
        let a = GrayImage::from_pixel(100, 50, image::Luma([10]));
        let mut b = a.clone();
        for y in 10..20 {
            for x in 30..40 {
                b.put_pixel(x, y, image::Luma([200]));
            }
        }
        let d = diff(&a, &b);
        assert_eq!(d.bbox, Some([30, 10, 10, 10]));
        assert!((d.ratio - 100.0 / 5000.0).abs() < 1e-6);
        assert_eq!(diff(&a, &a).bbox, None);
    }

    #[test]
    fn marks_draw_inside_bounds() {
        let mut img = RgbaImage::from_pixel(200, 100, Rgba([0, 0, 0, 255]));
        let e = Element {
            id: 1,
            name: "OK".into(),
            role: "Button".into(),
            value: None,
            automation_id: String::new(),
            rect: [190, 90, 50, 50], // partly off-screen: must not panic
            enabled: true,
            is_password: false,
        };
        draw_marks(&mut img, &[e], load_font().as_ref());
        assert_ne!(*img.get_pixel(190, 90), Rgba([0, 0, 0, 255]));
    }
}
