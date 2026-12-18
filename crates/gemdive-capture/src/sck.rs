//! Persistent `ScreenCaptureKit` (`SCStream`) capture wrapper for macOS 12.3+.
//!
//! Hardware-scales captured displays to `LIVE_MAX_LONG_EDGE` on the GPU and
//! pushes completed BGRA frames straight into `FrameCache` with zero subprocess
//! overhead.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gemdive_core::Rect;

use crate::{CapturedFrame, FrameCache, FrameMeta};

#[repr(C)]
struct GdSckStream {
    _private: [u8; 0],
}

type GdSckFrameCallback = extern "C" fn(
    ctx: *mut c_void,
    display_id: u32,
    origin_x: f64,
    origin_y: f64,
    logical_w: f64,
    logical_h: f64,
    width: u32,
    height: u32,
    bytes_per_row: u32,
    bgra: *const u8,
    timestamp_ms: u64,
);

extern "C" {
    fn gd_sck_start(
        display_id: u32,
        max_long_edge: u32,
        max_fps: u32,
        cb: GdSckFrameCallback,
        ctx: *mut c_void,
    ) -> *mut GdSckStream;
    fn gd_sck_set_display(stream: *mut GdSckStream, display_id: u32, max_long_edge: u32);
    fn gd_sck_is_running(stream: *const GdSckStream) -> bool;
    fn gd_sck_stop(stream: *mut GdSckStream);
}

struct SckContext {
    cache: Arc<Mutex<FrameCache>>,
    seq: AtomicU64,
}

extern "C" fn on_sck_frame(
    ctx: *mut c_void,
    display_id: u32,
    origin_x: f64,
    origin_y: f64,
    logical_w: f64,
    logical_h: f64,
    width: u32,
    height: u32,
    bytes_per_row: u32,
    bgra: *const u8,
    timestamp_ms: u64,
) {
    if ctx.is_null() || bgra.is_null() || width == 0 || height == 0 {
        return;
    }
    let w = width as usize;
    let h = height as usize;
    let bpr = bytes_per_row as usize;
    if bpr < w * 4 {
        return;
    }
    // SAFETY: `gd_sck_stop` drains the serial output queue before freeing `ctx`,
    // and `CVPixelBufferLockBaseAddress` holds the pixel buffer valid for this call.
    let state = unsafe { &*(ctx as *const SckContext) };
    let src = unsafe { std::slice::from_raw_parts(bgra, bpr * h) };

    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let src_row = &src[y * bpr..y * bpr + w * 4];
        let dst_row = &mut rgba[y * w * 4..(y + 1) * w * 4];
        for (s, d) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
        {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    }

    let seq = state.seq.fetch_add(1, Ordering::Relaxed) + 1;
    let scale = if logical_w > 0.0 {
        width as f64 / logical_w
    } else {
        1.0
    };
    let frame = CapturedFrame::new(
        FrameMeta {
            frame_id: format!("sck-{seq}"),
            captured_at_ms: timestamp_ms,
            display_id,
            crop: Rect {
                x: origin_x,
                y: origin_y,
                width: logical_w,
                height: logical_h,
            },
            scale,
        },
        width,
        height,
        Arc::new(rgba),
    );
    if let Ok(mut guard) = state.cache.lock() {
        guard.set_stream_active(true);
        guard.push(frame);
    }
}

pub struct SckStream {
    raw: *mut GdSckStream,
    ctx: *mut SckContext,
    cache: Arc<Mutex<FrameCache>>,
}

// SAFETY: The Objective-C bridge synchronizes all internal state on serial GCD queues.
unsafe impl Send for SckStream {}

impl SckStream {
    pub fn start(
        cache: Arc<Mutex<FrameCache>>,
        display_id: Option<u32>,
        max_long_edge: u32,
        max_fps: u32,
    ) -> Option<Self> {
        let ctx_box = Box::new(SckContext {
            cache: Arc::clone(&cache),
            seq: AtomicU64::new(0),
        });
        let ctx = Box::into_raw(ctx_box);
        let raw = unsafe {
            gd_sck_start(
                display_id.unwrap_or(0),
                max_long_edge,
                max_fps,
                on_sck_frame,
                ctx as *mut c_void,
            )
        };
        if raw.is_null() {
            unsafe {
                drop(Box::from_raw(ctx));
            }
            return None;
        }
        Some(Self { raw, ctx, cache })
    }

    pub fn set_display(&self, display_id: Option<u32>, max_long_edge: u32) {
        unsafe {
            gd_sck_set_display(self.raw, display_id.unwrap_or(0), max_long_edge);
        }
    }

    pub fn is_running(&self) -> bool {
        unsafe { gd_sck_is_running(self.raw) }
    }
}

impl Drop for SckStream {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.set_stream_active(false);
        }
        unsafe {
            // `gd_sck_stop` drains the output queue synchronously before returning,
            // guaranteeing `on_sck_frame` will never touch `self.ctx` again.
            gd_sck_stop(self.raw);
            drop(Box::from_raw(self.ctx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn start_and_immediate_drop_does_not_deadlock() {
        let cache = Arc::new(Mutex::new(FrameCache::new()));
        let stream = SckStream::start(cache, None, crate::LIVE_MAX_LONG_EDGE, crate::SCK_MAX_FPS);
        drop(stream);
    }

    #[test]
    #[ignore = "requires macOS WindowServer and Screen Recording permission"]
    fn bench_sck_vs_capture_display() {
        // Measure one-shot fallback capture_display (CGDisplay::image or screencapture).
        let mut fallback_ms = Vec::new();
        for i in 0..5 {
            let t0 = Instant::now();
            let res = crate::capture_display(None, format!("fb-{i}"), i as u64);
            let elapsed = t0.elapsed().as_millis();
            match res {
                Ok(f) => {
                    let jpeg = f.encode_live_jpeg().unwrap();
                    eprintln!("capture_display[{i}]: {elapsed} ms ({}x{}, {} bytes)", f.width, f.height, jpeg.len());
                    fallback_ms.push(elapsed);
                }
                Err(e) => {
                    eprintln!("capture_display[{i}] failed after {elapsed} ms: {e}");
                }
            }
        }

        // Measure persistent SCStream time-to-first-frame and wait_for_new cadence.
        let cache = Arc::new(Mutex::new(FrameCache::new()));
        let t_start = Instant::now();
        let stream = SckStream::start(Arc::clone(&cache), None, crate::LIVE_MAX_LONG_EDGE, crate::SCK_MAX_FPS);
        assert!(stream.is_some(), "SckStream::start returned None");
        let mut first = None;
        while t_start.elapsed() < Duration::from_secs(2) {
            if let Some(f) = cache.lock().unwrap().latest() {
                first = Some((t_start.elapsed().as_millis(), f));
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        match first {
            Some((ms, f)) => {
                let t_enc = Instant::now();
                let jpeg = f.encode_live_jpeg().unwrap();
                eprintln!(
                    "SCStream first frame: {ms} ms ({}x{}, JPEG encode {} us, {} bytes)",
                    f.width,
                    f.height,
                    t_enc.elapsed().as_micros(),
                    jpeg.len()
                );
            }
            None => eprintln!("SCStream did not deliver a frame within 2s (headless/no permission?)"),
        }
        drop(stream);
    }
}
