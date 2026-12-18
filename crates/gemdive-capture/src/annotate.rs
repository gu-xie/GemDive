//! Numbered candidate marker rendering (on a separate frame copy) and 1× JPEG
//! target cropping for the isolated consent review sheet.

use std::io::Cursor;
use std::sync::Arc;

use gemdive_core::Rect;
use image::codecs::jpeg::JpegEncoder;

use crate::{CaptureError, CapturedFrame};

/// Sapphire Facet Cobalt `#164BFF` for candidate outlines and badge pills.
const BADGE_BG: [u8; 4] = [0x16, 0x4B, 0xFF, 0xFF];
const BADGE_FG: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];

/// Minimal 3×5 bitmap font for digits `0`–`9` (15 bits, MSB at top-left).
const DIGITS_3X5: [u16; 10] = [
    0b111_101_101_101_111, // 0
    0b010_110_010_010_111, // 1
    0b111_001_111_100_111, // 2
    0b111_001_111_001_111, // 3
    0b101_101_111_001_001, // 4
    0b111_100_111_001_111, // 5
    0b111_100_111_101_111, // 6
    0b111_001_001_010_010, // 7
    0b111_101_111_101_111, // 8
    0b111_101_111_001_111, // 9
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkedBox {
    pub id: u32,
    pub rect: Rect,
}

fn set_px(buf: &mut [u8], w: u32, h: u32, x: i32, y: i32, color: [u8; 4]) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let idx = (y as usize * w as usize + x as usize) * 4;
    if idx + 3 < buf.len() {
        buf[idx..idx + 4].copy_from_slice(&color);
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(buf: &mut [u8], w: u32, h: u32, x0: i32, y0: i32, rw: i32, rh: i32, color: [u8; 4]) {
    for y in y0..(y0 + rh) {
        for x in x0..(x0 + rw) {
            set_px(buf, w, h, x, y, color);
        }
    }
}

fn stroke_rect(buf: &mut [u8], w: u32, h: u32, r: Rect, thickness: i32, color: [u8; 4]) {
    let x0 = r.x.round() as i32;
    let y0 = r.y.round() as i32;
    let rw = r.width.round() as i32;
    let rh = r.height.round() as i32;
    if rw <= 0 || rh <= 0 {
        return;
    }
    fill_rect(buf, w, h, x0, y0, rw, thickness, color);
    fill_rect(buf, w, h, x0, y0 + rh - thickness, rw, thickness, color);
    fill_rect(buf, w, h, x0, y0, thickness, rh, color);
    fill_rect(buf, w, h, x0 + rw - thickness, y0, thickness, rh, color);
}

fn draw_number_badge(buf: &mut [u8], w: u32, h: u32, x0: i32, y0: i32, id: u32, scale: i32) {
    let label = id.to_string();
    let s = scale.max(1);
    let glyph_w = 3 * s;
    let glyph_h = 5 * s;
    let gap = s;
    let pad = 2 * s;
    let total_w = pad * 2 + (label.len() as i32) * glyph_w + ((label.len() as i32) - 1) * gap;
    let total_h = pad * 2 + glyph_h;

    let bx = x0.clamp(0, (w as i32 - total_w).max(0));
    let by = y0.clamp(0, (h as i32 - total_h).max(0));
    fill_rect(buf, w, h, bx, by, total_w, total_h, BADGE_BG);

    for (ci, ch) in label.chars().enumerate() {
        let Some(d) = ch.to_digit(10) else { continue };
        let bits = DIGITS_3X5[d as usize];
        let gx = bx + pad + (ci as i32) * (glyph_w + gap);
        let gy = by + pad;
        for row in 0..5 {
            for col in 0..3 {
                let shift = 14 - (row * 3 + col);
                if (bits >> shift) & 1 == 1 {
                    fill_rect(buf, w, h, gx + col * s, gy + row * s, s, s, BADGE_FG);
                }
            }
        }
    }
}

/// Returns a **new** copy of `frame` with numbered outlines drawn around each
/// candidate box. The original frame remains untouched for pixel-patch matching.
pub fn render_marked_copy(frame: &CapturedFrame, boxes: &[MarkedBox]) -> CapturedFrame {
    let mut rgba = (*frame.rgba).clone();
    let scale = frame.meta.scale.round().max(1.0) as i32;
    let thickness = (2 * scale).max(2);
    for b in boxes {
        stroke_rect(&mut rgba, frame.width, frame.height, b.rect, thickness, BADGE_BG);
        draw_number_badge(
            &mut rgba,
            frame.width,
            frame.height,
            b.rect.x.round() as i32,
            b.rect.y.round() as i32 - 9 * scale,
            b.id,
            scale,
        );
    }
    CapturedFrame::new(
        frame.meta.clone(),
        frame.width,
        frame.height,
        Arc::new(rgba),
    )
}

/// Crops `rect` (in pixel coordinates, expanded by `padding_px` and clamped to
/// the frame bounds) and encodes it as JPEG for the isolated consent sheet.
pub fn crop_jpeg(
    frame: &CapturedFrame,
    rect: Rect,
    padding_px: u32,
    quality: u8,
) -> Result<Vec<u8>, CaptureError> {
    let pad = padding_px as f64;
    let x0 = ((rect.x - pad).max(0.0) as u32).min(frame.width.saturating_sub(1));
    let y0 = ((rect.y - pad).max(0.0) as u32).min(frame.height.saturating_sub(1));
    let x1 = ((rect.x + rect.width + pad).ceil() as u32).min(frame.width);
    let y1 = ((rect.y + rect.height + pad).ceil() as u32).min(frame.height);
    let cw = x1.saturating_sub(x0).max(1);
    let ch = y1.saturating_sub(y0).max(1);

    let stride = frame.width as usize * 4;
    if frame.rgba.len() < stride * frame.height as usize {
        return Err(CaptureError::Encode("invalid RGBA buffer".into()));
    }
    let mut rgb = vec![0u8; (cw as usize) * (ch as usize) * 3];
    for row in 0..ch as usize {
        let src_start = (y0 as usize + row) * stride + x0 as usize * 4;
        let dst_start = row * cw as usize * 3;
        for col in 0..cw as usize {
            let s = src_start + col * 4;
            let d = dst_start + col * 3;
            rgb[d] = frame.rgba[s];
            rgb[d + 1] = frame.rgba[s + 1];
            rgb[d + 2] = frame.rgba[s + 2];
        }
    }
    let mut buf = Vec::new();
    let mut cursor = Cursor::new(&mut buf);
    let mut enc = JpegEncoder::new_with_quality(&mut cursor, quality);
    enc.encode(&rgb, cw, ch, image::ExtendedColorType::Rgb8)
        .map_err(|e| CaptureError::Encode(e.to_string()))?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FrameMeta;

    fn blank_frame() -> CapturedFrame {
        let w = 120u32;
        let h = 80u32;
        CapturedFrame::new(
            FrameMeta {
                frame_id: "b".into(),
                captured_at_ms: 0,
                display_id: 1,
                crop: Rect {
                    x: 0.0,
                    y: 0.0,
                    width: w as f64,
                    height: h as f64,
                },
                scale: 1.0,
            },
            w,
            h,
            Arc::new(vec![0xFF; (w * h * 4) as usize]),
        )
    }

    #[test]
    fn marked_copy_preserves_original_and_draws_badge() {
        let orig = blank_frame();
        let marked = render_marked_copy(
            &orig,
            &[MarkedBox {
                id: 12,
                rect: Rect {
                    x: 20.0,
                    y: 25.0,
                    width: 40.0,
                    height: 18.0,
                },
            }],
        );
        // Original stays solid white.
        assert!(orig.rgba.iter().all(|&b| b == 0xFF));
        // Marked copy differs from original.
        assert_ne!(orig.rgba, marked.rgba);
        // Top-left pixel of border is Cobalt.
        let idx = (25 * 120 + 20) * 4;
        assert_eq!(&marked.rgba[idx..idx + 4], &BADGE_BG);
    }

    #[test]
    fn crops_target_region_to_jpeg() {
        let orig = blank_frame();
        let jpeg = crop_jpeg(
            &orig,
            Rect {
                x: 10.0,
                y: 10.0,
                width: 30.0,
                height: 20.0,
            },
            8,
            80,
        )
        .unwrap();
        // JPEG SOI marker.
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
    }
}
