//! Local display capture, bounded 30-frame ring buffer, 180 ms frame reuse
//! cache, 1 FPS deduplicated JPEG encoding, and pixel-patch verification.

pub mod annotate;
pub mod ocr;

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use annotate::{crop_jpeg, render_marked_copy, MarkedBox};
pub use ocr::recognize_text;

use gemdive_core::{Point, Rect};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, RgbaImage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Opensky-derived frame reuse window to avoid redundant captures between
/// rapid verification reads.
pub const FRAME_CACHE_TTL_MS: u64 = 180;

/// Maximum continuous Live upload cadence (1 FPS per stream).
pub const LIVE_STREAM_INTERVAL_MS: u64 = 1_000;

/// Maximum time (ms) to suppress unchanged frames before sending a keepalive
/// frame so full-duplex Live sessions do not assume screen sharing stopped.
pub const LIVE_FRAME_KEEPALIVE_MS: u64 = 5_000;

/// Maximum long edge (pixels) for continuous 1 FPS Live JPEG uploads.
pub const LIVE_MAX_LONG_EDGE: u32 = 1_280;

/// JPEG quality for continuous 1 FPS Live uploads.
pub const LIVE_JPEG_QUALITY: u8 = 80;

/// Capacity of the local 30 FPS ring buffer (~1 second of history).
pub const RING_BUFFER_CAPACITY: usize = 30;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("screen capture unavailable (grant Screen Recording permission)")]
    Unavailable,
    #[error("failed to encode frame: {0}")]
    Encode(String),
}

/// Metadata attached to a captured display observation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameMeta {
    pub frame_id: String,
    pub captured_at_ms: u64,
    pub display_id: u32,
    pub crop: Rect,
    pub scale: f64,
}

/// Geometry and label for an active physical/virtual display in global logical
/// display points (Quartz coordinates: primary top-left is `(0, 0)`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    /// 1-based screen index (`1` is the main display; others ordered left-to-right, top-to-bottom).
    pub index: u32,
    /// Platform display identifier (`CGDirectDisplayID` on macOS).
    pub id: u32,
    pub is_main: bool,
    pub bounds: Rect,
    pub scale: f64,
    /// Human-readable relative position: `"main"`, `"left"`, `"right"`, `"above"`, or `"below"`.
    pub position: String,
}

impl FrameMeta {
    /// Converts a resolution-independent `[0, 1000]` model coordinate into
    /// global display points within `self.crop`.
    pub fn normalized_to_display(&self, nx: f64, ny: f64) -> Point {
        let cx = nx.clamp(0.0, 1000.0) / 1000.0;
        let cy = ny.clamp(0.0, 1000.0) / 1000.0;
        Point {
            x: self.crop.x + self.crop.width * cx,
            y: self.crop.y + self.crop.height * cy,
        }
    }
}

/// A single RGBA frame stored in memory.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub meta: FrameMeta,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

impl CapturedFrame {
    /// Downscales (if needed) to `max_long_edge` and encodes as JPEG (`quality` 1..=100).
    pub fn encode_jpeg(&self, max_long_edge: u32, quality: u8) -> Result<Vec<u8>, CaptureError> {
        let img = RgbaImage::from_raw(self.width, self.height, (*self.rgba).clone())
            .ok_or_else(|| CaptureError::Encode("invalid RGBA buffer length".into()))?;
        let dyn_img = DynamicImage::ImageRgba8(img);
        let resized = if self.width.max(self.height) > max_long_edge {
            dyn_img.resize(max_long_edge, max_long_edge, FilterType::Triangle)
        } else {
            dyn_img
        };
        let rgb = resized.to_rgb8();
        let mut buf = Vec::new();
        let mut cursor = Cursor::new(&mut buf);
        let mut enc = JpegEncoder::new_with_quality(&mut cursor, quality);
        enc.encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| CaptureError::Encode(e.to_string()))?;
        Ok(buf)
    }

    /// SHA-256 digest of a downsampled luminance thumbnail (64×36) for fast
    /// deduplication of unchanged screens.
    pub fn content_hash(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.width.to_le_bytes());
        hasher.update(self.height.to_le_bytes());
        let step_x = (self.width / 64).max(1) as usize;
        let step_y = (self.height / 36).max(1) as usize;
        let stride = self.width as usize * 4;
        for y in (0..self.height as usize).step_by(step_y) {
            for x in (0..self.width as usize).step_by(step_x) {
                let idx = y * stride + x * 4;
                if idx + 2 < self.rgba.len() {
                    let luma = ((self.rgba[idx] as u16 * 77
                        + self.rgba[idx + 1] as u16 * 150
                        + self.rgba[idx + 2] as u16 * 29)
                        >> 8) as u8;
                    hasher.update([luma]);
                }
            }
        }
        hasher.finalize().into()
    }
}

/// Compares the mean absolute luminance difference of a pixel-space rectangle
/// between two frames. Returns `true` when the difference is `<= max_diff` (0..=255).
pub fn patch_matches(a: &CapturedFrame, b: &CapturedFrame, rect: Rect, max_diff: f64) -> bool {
    if a.width != b.width || a.height != b.height {
        return false;
    }
    let x0 = (rect.x.max(0.0) as u32).min(a.width);
    let y0 = (rect.y.max(0.0) as u32).min(a.height);
    let x1 = ((rect.x + rect.width).max(0.0) as u32).min(a.width);
    let y1 = ((rect.y + rect.height).max(0.0) as u32).min(a.height);
    if x1 <= x0 || y1 <= y0 {
        return false;
    }
    let stride = a.width as usize * 4;
    let mut sum = 0u64;
    let mut count = 0u64;
    for y in y0 as usize..y1 as usize {
        for x in x0 as usize..x1 as usize {
            let idx = y * stride + x * 4;
            let la = (a.rgba[idx] as i32 * 77
                + a.rgba[idx + 1] as i32 * 150
                + a.rgba[idx + 2] as i32 * 29)
                >> 8;
            let lb = (b.rgba[idx] as i32 * 77
                + b.rgba[idx + 1] as i32 * 150
                + b.rgba[idx + 2] as i32 * 29)
                >> 8;
            sum += (la - lb).unsigned_abs() as u64;
            count += 1;
        }
    }
    count > 0 && (sum as f64 / count as f64) <= max_diff
}

/// Bounded ring buffer paired with the 180 ms frame reuse cache.
#[derive(Debug, Default)]
pub struct FrameCache {
    ring: VecDeque<Arc<CapturedFrame>>,
}

impl FrameCache {
    pub fn new() -> Self {
        Self {
            ring: VecDeque::with_capacity(RING_BUFFER_CAPACITY),
        }
    }

    pub fn push(&mut self, frame: CapturedFrame) -> Arc<CapturedFrame> {
        let arc = Arc::new(frame);
        if self.ring.len() >= RING_BUFFER_CAPACITY {
            self.ring.pop_front();
        }
        self.ring.push_back(Arc::clone(&arc));
        arc
    }

    /// Returns the most recent frame if it was captured within `FRAME_CACHE_TTL_MS`.
    pub fn get_fresh(&self, now_ms: u64) -> Option<Arc<CapturedFrame>> {
        self.get_fresh_for(now_ms, None)
    }

    /// Returns the most recent frame for `display_id` (or any display when `None`)
    /// if it was captured within `FRAME_CACHE_TTL_MS`.
    pub fn get_fresh_for(&self, now_ms: u64, display_id: Option<u32>) -> Option<Arc<CapturedFrame>> {
        let latest = self.latest_for(display_id)?;
        if now_ms.saturating_sub(latest.meta.captured_at_ms) <= FRAME_CACHE_TTL_MS {
            Some(latest)
        } else {
            None
        }
    }

    pub fn latest(&self) -> Option<Arc<CapturedFrame>> {
        self.ring.back().cloned()
    }

    /// Returns the most recent cached frame matching `display_id` (or any when `None`).
    pub fn latest_for(&self, display_id: Option<u32>) -> Option<Arc<CapturedFrame>> {
        match display_id {
            None => self.ring.back().cloned(),
            Some(id) => self.ring.iter().rev().find(|f| f.meta.display_id == id).cloned(),
        }
    }

    pub fn len(&self) -> usize {
        self.ring.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }
}

/// Enforces the 1 FPS cadence and skips unchanged screens before encoding JPEG.
#[derive(Debug, Default)]
pub struct LiveFrameGate {
    last_sent_ms: Option<u64>,
    last_hash: Option<[u8; 32]>,
}

impl LiveFrameGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.last_sent_ms = None;
        self.last_hash = None;
    }

    /// Returns `Ok(Some(jpeg_bytes))` only when at least `LIVE_STREAM_INTERVAL_MS`
    /// has elapsed and the frame hash differs from the last sent frame.
    pub fn take_if_changed(
        &mut self,
        frame: &CapturedFrame,
        now_ms: u64,
    ) -> Result<Option<Vec<u8>>, CaptureError> {
        if let Some(prev) = self.last_sent_ms {
            if now_ms.saturating_sub(prev) < LIVE_STREAM_INTERVAL_MS {
                return Ok(None);
            }
        }
        let hash = frame.content_hash();
        let keepalive_due = self
            .last_sent_ms
            .is_some_and(|prev| now_ms.saturating_sub(prev) >= LIVE_FRAME_KEEPALIVE_MS);
        if self.last_hash == Some(hash) && !keepalive_due {
            return Ok(None);
        }
        let jpeg = frame.encode_jpeg(LIVE_MAX_LONG_EDGE, LIVE_JPEG_QUALITY)?;
        self.last_sent_ms = Some(now_ms);
        self.last_hash = Some(hash);
        Ok(Some(jpeg))
    }
}

/// Dedicated background capture worker that keeps `FrameCache` warm while
/// `should_capture` returns `true` (e.g. `Watch` / `Do` mode, non-secure input).
pub struct CaptureWorker {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CaptureWorker {
    pub fn start<F>(
        cache: Arc<Mutex<FrameCache>>,
        interval_ms: u64,
        should_capture: F,
    ) -> Self
    where
        F: Fn() -> bool + Send + 'static,
    {
        Self::start_for_display(cache, interval_ms, should_capture, || None)
    }

    pub fn start_for_display<F, D>(
        cache: Arc<Mutex<FrameCache>>,
        interval_ms: u64,
        should_capture: F,
        target_display: D,
    ) -> Self
    where
        F: Fn() -> bool + Send + 'static,
        D: Fn() -> Option<u32> + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let interval = Duration::from_millis(interval_ms.max(33));
        let thread = std::thread::Builder::new()
            .name("gemdive-capture".into())
            .spawn(move || {
                let mut seq = 0u64;
                while !stop_flag.load(Ordering::Acquire) {
                    if should_capture() {
                        seq += 1;
                        let ts = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as u64);
                        if let Ok(frame) =
                            capture_display(target_display(), format!("warm-{seq}"), ts)
                        {
                            if let Ok(mut guard) = cache.lock() {
                                guard.push(frame);
                            }
                        }
                    }
                    std::thread::sleep(interval);
                }
            })
            .ok();
        Self { stop, thread }
    }
}

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Computes the relative position label of `bounds` with respect to `main`.
pub(crate) fn relative_position(bounds: Rect, main: Rect) -> &'static str {
    let dx = bounds.center().x - main.center().x;
    let dy = bounds.center().y - main.center().y;
    if dx.abs() >= dy.abs() {
        if dx < 0.0 {
            "left"
        } else {
            "right"
        }
    } else if dy < 0.0 {
        "above"
    } else {
        "below"
    }
}

/// Lists all active displays with the main display first (`index = 1`),
/// followed by remaining displays ordered left-to-right, top-to-bottom.
pub fn list_displays() -> Vec<DisplayInfo> {
    #[cfg(target_os = "macos")]
    {
        macos::list_displays()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Resolves a display by platform `id`, falling back to the main display.
pub fn resolve_display(display_id: Option<u32>) -> Option<DisplayInfo> {
    let displays = list_displays();
    if let Some(id) = display_id {
        if let Some(found) = displays.iter().find(|d| d.id == id) {
            return Some(found.clone());
        }
    }
    displays
        .iter()
        .find(|d| d.is_main)
        .or_else(|| displays.first())
        .cloned()
}

/// Returns the active display containing `pt` in global logical display points.
pub fn display_containing_point(pt: Point) -> Option<DisplayInfo> {
    list_displays().into_iter().find(|d| d.bounds.contains(pt))
}

/// Returns the logical bounds of the specified display (or the primary display
/// when `None` or not found) in global display points.
pub fn display_bounds(display_id: Option<u32>) -> Option<Rect> {
    if let Some(info) = resolve_display(display_id) {
        return Some(info.bounds);
    }
    main_display_bounds()
}

/// Returns the logical bounds of the primary display in global display points.
pub fn main_display_bounds() -> Option<Rect> {
    #[cfg(target_os = "macos")]
    {
        let bounds = core_graphics::display::CGDisplay::main().bounds();
        if bounds.size.width > 0.0 && bounds.size.height > 0.0 {
            Some(Rect {
                x: bounds.origin.x,
                y: bounds.origin.y,
                width: bounds.size.width,
                height: bounds.size.height,
            })
        } else {
            None
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Captures a snapshot of `display_id` (or the primary display when `None`) at `now_ms`.
pub fn capture_display(
    display_id: Option<u32>,
    frame_id: String,
    now_ms: u64,
) -> Result<CapturedFrame, CaptureError> {
    #[cfg(target_os = "macos")]
    {
        macos::capture_display(display_id, frame_id, now_ms)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (display_id, frame_id, now_ms);
        Err(CaptureError::Unavailable)
    }
}

/// Captures a snapshot of the primary display at `now_ms`.
pub fn capture_main_display(frame_id: String, now_ms: u64) -> Result<CapturedFrame, CaptureError> {
    capture_display(None, frame_id, now_ms)
}

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::Arc;

    use core_graphics::display::CGDisplay;
    use gemdive_core::Rect;

    use super::{relative_position, CaptureError, CapturedFrame, DisplayInfo, FrameMeta};

    pub fn list_displays() -> Vec<DisplayInfo> {
        let ids = CGDisplay::active_displays().unwrap_or_else(|_| vec![CGDisplay::main().id]);
        let mut raw: Vec<(u32, bool, Rect, f64)> = ids
            .into_iter()
            .filter_map(|id| {
                let d = CGDisplay::new(id);
                let b = d.bounds();
                if b.size.width <= 0.0 || b.size.height <= 0.0 {
                    return None;
                }
                let scale = d
                    .display_mode()
                    .map(|m| {
                        let pw = m.pixel_width() as f64;
                        if b.size.width > 0.0 && pw > 0.0 {
                            (pw / b.size.width).max(1.0)
                        } else {
                            1.0
                        }
                    })
                    .unwrap_or(1.0);
                Some((
                    id,
                    d.is_main(),
                    Rect {
                        x: b.origin.x,
                        y: b.origin.y,
                        width: b.size.width,
                        height: b.size.height,
                    },
                    scale,
                ))
            })
            .collect();
        raw.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.2.x.total_cmp(&b.2.x))
                .then_with(|| a.2.y.total_cmp(&b.2.y))
        });
        let main_rect = raw
            .first()
            .map(|r| r.2)
            .unwrap_or(Rect {
                x: 0.0,
                y: 0.0,
                width: 1440.0,
                height: 900.0,
            });
        raw.into_iter()
            .enumerate()
            .map(|(idx, (id, is_main, bounds, scale))| DisplayInfo {
                index: (idx + 1) as u32,
                id,
                is_main,
                bounds,
                scale,
                position: if is_main {
                    "main".into()
                } else {
                    relative_position(bounds, main_rect).into()
                },
            })
            .collect()
    }

    pub fn capture_display(
        display_id: Option<u32>,
        frame_id: String,
        now_ms: u64,
    ) -> Result<CapturedFrame, CaptureError> {
        let display = match display_id {
            Some(id) => {
                let d = CGDisplay::new(id);
                let b = d.bounds();
                if b.size.width > 0.0 && b.size.height > 0.0 {
                    d
                } else {
                    CGDisplay::main()
                }
            }
            None => CGDisplay::main(),
        };
        let bounds = display.bounds();
        let crop = Rect {
            x: bounds.origin.x,
            y: bounds.origin.y,
            width: bounds.size.width,
            height: bounds.size.height,
        };
        let Some(image) = display.image() else {
            return capture_via_screencapture(frame_id, now_ms, display.id, crop, display.is_main());
        };
        let width = image.width() as u32;
        let height = image.height() as u32;
        let bpp = image.bits_per_pixel() / 8;
        if width == 0 || height == 0 || bpp < 4 {
            return Err(CaptureError::Unavailable);
        }
        let bytes_per_row = image.bytes_per_row();
        let raw = image.data();
        let src = raw.bytes();

        // CoreGraphics returns BGRA; convert to tightly packed RGBA.
        let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
        for y in 0..height as usize {
            let row_start = y * bytes_per_row;
            let dst_start = y * (width as usize) * 4;
            for x in 0..width as usize {
                let s = row_start + x * bpp;
                let d = dst_start + x * 4;
                if s + 3 < src.len() {
                    rgba[d] = src[s + 2];
                    rgba[d + 1] = src[s + 1];
                    rgba[d + 2] = src[s];
                    rgba[d + 3] = src[s + 3];
                }
            }
        }

        let scale = if bounds.size.width > 0.0 {
            width as f64 / bounds.size.width
        } else {
            1.0
        };

        Ok(CapturedFrame {
            meta: FrameMeta {
                frame_id,
                captured_at_ms: now_ms,
                display_id: display.id,
                crop: Rect {
                    x: bounds.origin.x,
                    y: bounds.origin.y,
                    width: bounds.size.width,
                    height: bounds.size.height,
                },
                scale,
            },
            width,
            height,
            rgba: Arc::new(rgba),
        })
    }

    /// Fallback when `CGDisplay::image()` returns `None` on newer macOS SDKs.
    fn capture_via_screencapture(
        frame_id: String,
        now_ms: u64,
        display_id: u32,
        crop: Rect,
        is_main: bool,
    ) -> Result<CapturedFrame, CaptureError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = std::env::temp_dir().join(format!(
            "gemdive-cap-{}-{now_ms}-{seq}.jpg",
            std::process::id()
        ));
        let mut cmd = std::process::Command::new("/usr/sbin/screencapture");
        cmd.args(["-x", "-t", "jpg"]);
        if is_main {
            cmd.arg("-m");
        } else {
            // Capture the exact Quartz display rect so index ordering cannot drift.
            let rect_arg = format!(
                "{},{},{},{}",
                crop.x.round() as i64,
                crop.y.round() as i64,
                crop.width.round().max(1.0) as i64,
                crop.height.round().max(1.0) as i64
            );
            cmd.args(["-R", &rect_arg]);
        }
        let status = cmd
            .arg(&tmp)
            .status()
            .map_err(|_| CaptureError::Unavailable)?;
        let bytes = std::fs::read(&tmp);
        let _ = std::fs::remove_file(&tmp);
        if !status.success() {
            return Err(CaptureError::Unavailable);
        }
        let bytes = bytes.map_err(|_| CaptureError::Unavailable)?;
        let img = image::load_from_memory(&bytes)
            .map_err(|e| CaptureError::Encode(e.to_string()))?
            .to_rgba8();
        let width = img.width();
        let height = img.height();
        let scale = if crop.width > 0.0 {
            width as f64 / crop.width
        } else {
            1.0
        };
        Ok(CapturedFrame {
            meta: FrameMeta {
                frame_id,
                captured_at_ms: now_ms,
                display_id,
                crop,
                scale,
            },
            width,
            height,
            rgba: Arc::new(img.into_raw()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_frame(id: &str, ts: u64, w: u32, h: u32, color: [u8; 4]) -> CapturedFrame {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            rgba.extend_from_slice(&color);
        }
        CapturedFrame {
            meta: FrameMeta {
                frame_id: id.into(),
                captured_at_ms: ts,
                display_id: 1,
                crop: Rect {
                    x: 0.0,
                    y: 0.0,
                    width: w as f64,
                    height: h as f64,
                },
                scale: 1.0,
            },
            width: w,
            height: h,
            rgba: Arc::new(rgba),
        }
    }

    #[test]
    fn maps_normalized_coords_into_crop() {
        let meta = FrameMeta {
            frame_id: "f-1".into(),
            captured_at_ms: 0,
            display_id: 1,
            crop: Rect {
                x: 100.0,
                y: 50.0,
                width: 1200.0,
                height: 800.0,
            },
            scale: 2.0,
        };
        assert_eq!(
            meta.normalized_to_display(500.0, 250.0),
            Point { x: 700.0, y: 250.0 }
        );
        assert_eq!(
            meta.normalized_to_display(-10.0, 1200.0),
            Point {
                x: 100.0,
                y: 850.0
            }
        );
    }

    #[test]
    fn frame_cache_respects_ttl_and_ring_capacity() {
        let mut cache = FrameCache::new();
        for i in 0..(RING_BUFFER_CAPACITY as u64 + 5) {
            cache.push(solid_frame(&format!("f-{i}"), i * 33, 8, 8, [10, 20, 30, 255]));
        }
        assert_eq!(cache.len(), RING_BUFFER_CAPACITY);
        let latest_ts = (RING_BUFFER_CAPACITY as u64 + 4) * 33;
        assert!(cache.get_fresh(latest_ts + FRAME_CACHE_TTL_MS).is_some());
        assert!(cache.get_fresh(latest_ts + FRAME_CACHE_TTL_MS + 1).is_none());
    }

    #[test]
    fn patch_matches_detects_shift() {
        let a = solid_frame("a", 0, 16, 16, [20, 20, 20, 255]);
        let b = solid_frame("b", 10, 16, 16, [22, 22, 22, 255]);
        let c = solid_frame("c", 20, 16, 16, [220, 220, 220, 255]);
        let r = Rect {
            x: 2.0,
            y: 2.0,
            width: 8.0,
            height: 8.0,
        };
        assert!(patch_matches(&a, &b, r, 5.0));
        assert!(!patch_matches(&a, &c, r, 5.0));
    }

    #[test]
    fn live_gate_enforces_1fps_and_deduplicates() {
        let mut gate = LiveFrameGate::new();
        let f1 = solid_frame("1", 0, 64, 64, [10, 18, 48, 255]);
        let f2 = solid_frame("2", 500, 64, 64, [22, 75, 255, 255]);
        let f3 = solid_frame("3", 1200, 64, 64, [10, 18, 48, 255]);
        let f4 = solid_frame("4", 1500, 64, 64, [67, 240, 247, 255]);

        assert!(gate.take_if_changed(&f1, 0).unwrap().is_some());
        // Too soon (< 1000 ms).
        assert!(gate.take_if_changed(&f2, 500).unwrap().is_none());
        // Elapsed, but unchanged content (before keepalive).
        assert!(gate.take_if_changed(&f3, 1200).unwrap().is_none());
        // Unchanged content after keepalive interval is resent.
        assert!(gate.take_if_changed(&f3, 5200).unwrap().is_some());
        // Elapsed and changed.
        assert!(gate.take_if_changed(&f4, 6500).unwrap().is_some());
    }

    #[test]
    fn maps_negative_origin_secondary_display_and_positions() {
        let main = Rect { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 };
        let left = Rect { x: -1440.0, y: 0.0, width: 1440.0, height: 900.0 };
        let right = Rect { x: 1920.0, y: 0.0, width: 1920.0, height: 1080.0 };
        let above = Rect { x: 0.0, y: -1080.0, width: 1920.0, height: 1080.0 };
        assert_eq!(relative_position(left, main), "left");
        assert_eq!(relative_position(right, main), "right");
        assert_eq!(relative_position(above, main), "above");

        let meta = FrameMeta {
            frame_id: "f-left".into(),
            captured_at_ms: 0,
            display_id: 2,
            crop: left,
            scale: 2.0,
        };
        assert_eq!(
            meta.normalized_to_display(500.0, 500.0),
            Point { x: -720.0, y: 450.0 }
        );
    }

    #[test]
    fn frame_cache_filters_by_display_id() {
        let mut cache = FrameCache::new();
        let mut f1 = solid_frame("a", 100, 8, 8, [1, 2, 3, 255]);
        f1.meta.display_id = 1;
        let mut f2 = solid_frame("b", 120, 8, 8, [4, 5, 6, 255]);
        f2.meta.display_id = 2;
        cache.push(f1);
        cache.push(f2);
        assert_eq!(cache.latest_for(Some(1)).unwrap().meta.frame_id, "a");
        assert_eq!(cache.latest_for(Some(2)).unwrap().meta.frame_id, "b");
        assert!(cache.get_fresh_for(150, Some(3)).is_none());
    }
}
