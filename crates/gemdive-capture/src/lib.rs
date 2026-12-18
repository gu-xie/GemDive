//! Local display capture, bounded 30-frame ring buffer, 180 ms frame reuse
//! cache, 1 FPS deduplicated JPEG encoding, and pixel-patch verification.

pub mod annotate;
pub mod ocr;
#[cfg(target_os = "macos")]
pub mod sck;

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use annotate::{crop_jpeg, render_marked_copy, MarkedBox};
pub use ocr::recognize_text;

use gemdive_core::{Point, Rect};
use image::codecs::jpeg::JpegEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Frame reuse window (kept comfortably above `CaptureWorker`'s 350 ms cadence
/// so hot-path reads hit the cache instead of spawning redundant captures).
pub const FRAME_CACHE_TTL_MS: u64 = 450;

/// Maximum continuous Live upload cadence (1 FPS per stream).
pub const LIVE_STREAM_INTERVAL_MS: u64 = 1_000;

/// Maximum time (ms) to suppress unchanged frames before sending a keepalive
/// frame so full-duplex Live sessions do not assume screen sharing stopped.
pub const LIVE_FRAME_KEEPALIVE_MS: u64 = 5_000;

/// Maximum long edge (pixels) for continuous Live JPEG uploads.
/// 1024 px keeps UI text crisp while cutting encode time and upload bytes ~45% vs 1280 px.
pub const LIVE_MAX_LONG_EDGE: u32 = 1_024;

/// JPEG quality for continuous Live JPEG uploads.
pub const LIVE_JPEG_QUALITY: u8 = 72;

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

/// A single RGBA frame stored in memory with lazy, shared caches for its
/// content digest and Live-sized JPEG so callers never clone or re-encode the
/// same frame twice.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub meta: FrameMeta,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
    hash_cache: Arc<OnceLock<[u8; 32]>>,
    live_jpeg_cache: Arc<OnceLock<Arc<Vec<u8>>>>,
}

/// Directly downscales packed RGBA bytes into tightly packed RGB8 using
/// fixed-point bilinear sampling without cloning or allocating an intermediate
/// RGBA `DynamicImage`.
fn downscale_rgba_to_rgb(rgba: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut rgb = vec![0u8; dw * dh * 3];
    if sw == dw && sh == dh {
        for (i, dst) in rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let s = i * 4;
            dst[0] = rgba[s];
            dst[1] = rgba[s + 1];
            dst[2] = rgba[s + 2];
        }
        return rgb;
    }
    let scale_x = sw as f64 / dw as f64;
    let scale_y = sh as f64 / dh as f64;
    let max_x = sw - 1;
    let max_y = sh - 1;
    let row_stride = sw * 4;
    let mut x_map = Vec::with_capacity(dw);
    for dx in 0..dw {
        let sx = ((dx as f64 + 0.5) * scale_x - 0.5).clamp(0.0, max_x as f64);
        let x0 = sx as usize;
        let x1 = (x0 + 1).min(max_x);
        let fx = ((sx - x0 as f64) * 256.0 + 0.5) as u32;
        x_map.push((x0 * 4, x1 * 4, fx));
    }
    for dy in 0..dh {
        let sy = ((dy as f64 + 0.5) * scale_y - 0.5).clamp(0.0, max_y as f64);
        let y0 = sy as usize;
        let y1 = (y0 + 1).min(max_y);
        let fy = ((sy - y0 as f64) * 256.0 + 0.5) as u32;
        let iy = 256 - fy;
        let r0 = &rgba[y0 * row_stride..y0 * row_stride + row_stride];
        let r1 = &rgba[y1 * row_stride..y1 * row_stride + row_stride];
        let out_row = &mut rgb[dy * dw * 3..(dy + 1) * dw * 3];
        for (dx, &(x0, x1, fx)) in x_map.iter().enumerate() {
            let ix = 256 - fx;
            let o = dx * 3;
            for c in 0..3 {
                let top = r0[x0 + c] as u32 * ix + r0[x1 + c] as u32 * fx;
                let bot = r1[x0 + c] as u32 * ix + r1[x1 + c] as u32 * fx;
                out_row[o + c] = ((top * iy + bot * fy + 32_768) >> 16) as u8;
            }
        }
    }
    rgb
}

impl CapturedFrame {
    pub fn new(meta: FrameMeta, width: u32, height: u32, rgba: Arc<Vec<u8>>) -> Self {
        Self {
            meta,
            width,
            height,
            rgba,
            hash_cache: Arc::new(OnceLock::new()),
            live_jpeg_cache: Arc::new(OnceLock::new()),
        }
    }

    /// Downscales (if needed) to `max_long_edge` and encodes as JPEG (`quality` 1..=100).
    pub fn encode_jpeg(&self, max_long_edge: u32, quality: u8) -> Result<Vec<u8>, CaptureError> {
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| CaptureError::Encode("frame dimensions overflow".into()))?;
        if self.width == 0 || self.height == 0 || self.rgba.len() != expected {
            return Err(CaptureError::Encode("invalid RGBA buffer length".into()));
        }
        let long = self.width.max(self.height);
        let (dst_w, dst_h) = if long > max_long_edge && max_long_edge > 0 {
            let ratio = max_long_edge as f64 / long as f64;
            (
                ((self.width as f64 * ratio).round() as u32).max(1),
                ((self.height as f64 * ratio).round() as u32).max(1),
            )
        } else {
            (self.width, self.height)
        };
        let rgb = downscale_rgba_to_rgb(&self.rgba, self.width, self.height, dst_w, dst_h);
        let mut buf = Vec::with_capacity((dst_w as usize * dst_h as usize) / 6);
        let mut cursor = Cursor::new(&mut buf);
        let mut enc = JpegEncoder::new_with_quality(&mut cursor, quality);
        enc.encode(&rgb, dst_w, dst_h, image::ExtendedColorType::Rgb8)
            .map_err(|e| CaptureError::Encode(e.to_string()))?;
        Ok(buf)
    }

    /// Returns the cached Live-resolution JPEG (`LIVE_MAX_LONG_EDGE`, `LIVE_JPEG_QUALITY`),
    /// encoding at most once per captured frame.
    pub fn encode_live_jpeg(&self) -> Result<Arc<Vec<u8>>, CaptureError> {
        if let Some(cached) = self.live_jpeg_cache.get() {
            return Ok(Arc::clone(cached));
        }
        let encoded = Arc::new(self.encode_jpeg(LIVE_MAX_LONG_EDGE, LIVE_JPEG_QUALITY)?);
        let stored = self.live_jpeg_cache.get_or_init(|| Arc::clone(&encoded));
        Ok(Arc::clone(stored))
    }

    /// SHA-256 digest of a downsampled luminance thumbnail (64×36) for fast
    /// deduplication of unchanged screens (cached per frame).
    pub fn content_hash(&self) -> [u8; 32] {
        *self.hash_cache.get_or_init(|| {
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
        })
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

/// Maximum FPS requested from the persistent `ScreenCaptureKit` stream.
/// On macOS 14+, `SCStream` is event-driven and only delivers frames on change.
pub const SCK_MAX_FPS: u32 = 15;

/// Bounded ring buffer paired with the frame reuse cache and a condition
/// variable so callers can await the next hardware-captured `SCStream` frame
/// instead of spawning a blocking `screencapture` subprocess.
#[derive(Debug)]
pub struct FrameCache {
    ring: VecDeque<Arc<CapturedFrame>>,
    version: u64,
    stream_active: bool,
    notify: Arc<Condvar>,
}

impl Default for FrameCache {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameCache {
    pub fn new() -> Self {
        Self {
            ring: VecDeque::with_capacity(RING_BUFFER_CAPACITY),
            version: 0,
            stream_active: false,
            notify: Arc::new(Condvar::new()),
        }
    }

    pub fn push(&mut self, frame: CapturedFrame) -> Arc<CapturedFrame> {
        let arc = Arc::new(frame);
        if self.ring.len() >= RING_BUFFER_CAPACITY {
            self.ring.pop_front();
        }
        self.ring.push_back(Arc::clone(&arc));
        self.version = self.version.wrapping_add(1);
        self.notify.notify_all();
        arc
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn is_stream_active(&self) -> bool {
        self.stream_active
    }

    pub fn set_stream_active(&mut self, active: bool) {
        self.stream_active = active;
        if !active {
            self.notify.notify_all();
        }
    }

    /// Blocks up to `timeout` waiting for a frame pushed after `since_version`
    /// for `display_id` (or any display when `None`). Returns immediately if
    /// the frame already arrived or if the underlying `SCStream` stops.
    pub fn wait_for_new(
        cache: &Mutex<FrameCache>,
        since_version: u64,
        display_id: Option<u32>,
        timeout: Duration,
    ) -> Option<Arc<CapturedFrame>> {
        let deadline = Instant::now() + timeout;
        let mut guard = cache.lock().ok()?;
        let notify = Arc::clone(&guard.notify);
        loop {
            if guard.version != since_version {
                if let Some(latest) = guard.latest() {
                    if display_id.is_none_or(|id| latest.meta.display_id == id) {
                        return Some(latest);
                    }
                }
            }
            if !guard.stream_active {
                return None;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let (next_guard, res) = notify.wait_timeout(guard, remaining).ok()?;
            guard = next_guard;
            if res.timed_out() {
                return if guard.version != since_version {
                    guard
                        .latest()
                        .filter(|f| display_id.is_none_or(|id| f.meta.display_id == id))
                } else {
                    None
                };
            }
        }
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
        let jpeg = (*frame.encode_live_jpeg()?).clone();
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
                #[cfg(target_os = "macos")]
                let mut stream: Option<sck::SckStream> = None;
                #[cfg(target_os = "macos")]
                let mut stream_display: Option<u32> = None;
                #[cfg(target_os = "macos")]
                let mut stream_started_at: Option<Instant> = None;

                while !stop_flag.load(Ordering::Acquire) {
                    if should_capture() {
                        let desired = target_display();
                        #[cfg(target_os = "macos")]
                        {
                            let stream_ok = stream.as_ref().is_some_and(|s| s.is_running());
                            if stream.is_none() {
                                stream = sck::SckStream::start(
                                    Arc::clone(&cache),
                                    desired,
                                    LIVE_MAX_LONG_EDGE,
                                    SCK_MAX_FPS,
                                );
                                stream_display = desired;
                                stream_started_at = Some(Instant::now());
                            } else if desired != stream_display {
                                if let Some(s) = stream.as_ref() {
                                    s.set_display(desired, LIVE_MAX_LONG_EDGE);
                                }
                                stream_display = desired;
                            } else if !stream_ok
                                && stream_started_at
                                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(3))
                            {
                                // Restart if SCStream failed or stopped (e.g. display hotplug).
                                stream = None;
                            }
                            let delivered =
                                cache.lock().map(|c| c.is_stream_active()).unwrap_or(false);
                            if stream_ok && delivered {
                                // SCStream pushes frames directly on change; just watch for stop/switch.
                                std::thread::sleep(Duration::from_millis(50));
                                continue;
                            }
                        }
                        seq += 1;
                        let ts = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as u64);
                        if let Ok(frame) = capture_display(desired, format!("warm-{seq}"), ts) {
                            if let Ok(mut guard) = cache.lock() {
                                guard.push(frame);
                            }
                        }
                    } else {
                        #[cfg(target_os = "macos")]
                        if stream.is_some() {
                            stream = None;
                            stream_started_at = None;
                        }
                    }
                    std::thread::sleep(interval);
                }
                #[cfg(target_os = "macos")]
                drop(stream);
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

        Ok(CapturedFrame::new(
            FrameMeta {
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
            Arc::new(rgba),
        ))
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
        Ok(CapturedFrame::new(
            FrameMeta {
                frame_id,
                captured_at_ms: now_ms,
                display_id,
                crop,
                scale,
            },
            width,
            height,
            Arc::new(img.into_raw()),
        ))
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
        CapturedFrame::new(
            FrameMeta {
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
            w,
            h,
            Arc::new(rgba),
        )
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

    #[test]
    fn downscale_and_encode_live_jpeg_caches_per_frame() {
        let w = 2560u32;
        let h = 1440u32;
        let frame = solid_frame("hi", 10, w, h, [24, 96, 220, 255]);
        let t0 = std::time::Instant::now();
        let a = frame.encode_live_jpeg().unwrap();
        let first_ms = t0.elapsed().as_millis();
        let t1 = std::time::Instant::now();
        let b = frame.encode_live_jpeg().unwrap();
        let second_us = t1.elapsed().as_micros();
        assert!(a.starts_with(&[0xFF, 0xD8]));
        assert!(Arc::ptr_eq(&a, &b));
        let decoded = image::load_from_memory(&a).unwrap();
        assert_eq!(decoded.width(), LIVE_MAX_LONG_EDGE);
        assert_eq!(decoded.height(), 576);
        eprintln!("2560x1440 -> 1024x576 JPEG: {first_ms} ms ({} bytes), cache hit: {second_us} us", a.len());

        // Pre-scaled 1024x576 frame (as delivered by ScreenCaptureKit GPU scaling).
        let gpu_scaled = solid_frame("sck", 11, LIVE_MAX_LONG_EDGE, 576, [24, 96, 220, 255]);
        let t2 = Instant::now();
        let c = gpu_scaled.encode_live_jpeg().unwrap();
        eprintln!("1024x576 (SCStream GPU-scaled) -> JPEG: {} us ({} bytes)", t2.elapsed().as_micros(), c.len());
    }

    #[test]
    fn wait_for_new_wakes_immediately_on_push_and_filters_display() {
        let cache = Arc::new(Mutex::new(FrameCache::new()));
        let since = {
            let mut g = cache.lock().unwrap();
            g.set_stream_active(true);
            g.version()
        };
        let producer = Arc::clone(&cache);
        let t0 = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(12));
            let mut wrong = solid_frame("w", 1, 4, 4, [0, 0, 0, 255]);
            wrong.meta.display_id = 99;
            producer.lock().unwrap().push(wrong);
            std::thread::sleep(Duration::from_millis(8));
            let mut right = solid_frame("r", 2, 4, 4, [1, 2, 3, 255]);
            right.meta.display_id = 7;
            producer.lock().unwrap().push(right);
        });
        let got = FrameCache::wait_for_new(&cache, since, Some(7), Duration::from_millis(500));
        assert_eq!(got.unwrap().meta.frame_id, "r");
        assert!(t0.elapsed() < Duration::from_millis(200));
    }
}
