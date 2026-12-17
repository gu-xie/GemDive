//! ScreenCaptureKit 30 FPS ring buffer, 180 ms frame reuse cache, 1 FPS
//! deduplicated JPEG emission, and pixel-patch verification.
//!
//! Full capture pipeline is wired in Milestone 2.

use gemdive_core::{Point, Rect};
use serde::{Deserialize, Serialize};

/// Opensky-derived frame reuse window to avoid redundant captures between
/// rapid verification reads.
pub const FRAME_CACHE_TTL_MS: u64 = 180;

/// Maximum continuous Live upload cadence (1 FPS per stream).
pub const LIVE_STREAM_INTERVAL_MS: u64 = 1_000;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
