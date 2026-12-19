use gemdive_capture::CapturedFrame;
use gemdive_core::{guard::DEFAULT_PATCH_MAX_DIFF, ActionKind, Point, Proposal};
use std::{collections::VecDeque, sync::Arc};

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Window {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    owner: u64,
}
#[cfg(target_os = "macos")]
extern "C" {
    fn gd_windows(out: *mut Window, limit: usize) -> usize;
    fn gd_focus() -> u64;
}
fn windows() -> Vec<Window> {
    #[cfg(target_os = "macos")]
    {
        let mut v = vec![Window::default(); 256];
        let n = unsafe { gd_windows(v.as_mut_ptr(), v.len()) };
        v.truncate(n);
        v
    }
    #[cfg(not(target_os = "macos"))]
    Vec::new()
}
fn focus() -> u64 {
    #[cfg(target_os = "macos")]
    unsafe {
        gd_focus()
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}
fn owner(list: &[Window], pt: Point) -> Option<u64> {
    list.iter()
        .find(|w| pt.x >= w.x && pt.y >= w.y && pt.x < w.x + w.w && pt.y < w.y + w.h)
        .map(|w| w.owner)
}
// Compare the same neighborhood in display points even when the live stream
// and a one-shot Retina capture have different pixel dimensions.
fn unchanged(old: &CapturedFrame, new: &CapturedFrame, pt: Point) -> bool {
    let bounds = old.meta.crop;
    if bounds != new.meta.crop || !bounds.contains(pt) || old.meta.display_id != new.meta.display_id
    {
        return false;
    }
    let sample = |f: &CapturedFrame, x: f64, y: f64| {
        let col = ((x - bounds.x) / bounds.width * f.width as f64) as usize;
        let row = ((y - bounds.y) / bounds.height * f.height as f64) as usize;
        let i = (row * f.width as usize + col) * 4;
        let rgb = f.rgba.get(i..i + 3)?;
        Some((rgb[0] as i32 * 77 + rgb[1] as i32 * 150 + rgb[2] as i32 * 29) >> 8)
    };
    let mut total = 0;
    let mut n = 0;
    for dy in -16..16 {
        for dx in -16..16 {
            let x = pt.x + dx as f64;
            let y = pt.y + dy as f64;
            if x < bounds.x
                || y < bounds.y
                || x >= bounds.x + bounds.width
                || y >= bounds.y + bounds.height
            {
                continue;
            }
            let (Some(a), Some(b)) = (sample(old, x, y), sample(new, x, y)) else {
                return false;
            };
            total += (a - b).abs();
            n += 1;
        }
    }
    n > 0 && total as f64 <= DEFAULT_PATCH_MAX_DIFF * n as f64
}
#[derive(Clone)]
pub struct Observation {
    pub frame: Arc<CapturedFrame>,
    windows: Vec<Window>,
    focus: u64,
}
impl Observation {
    pub fn new(frame: Arc<CapturedFrame>) -> Self {
        Self {
            frame,
            windows: windows(),
            focus: focus(),
        }
    }
    pub fn permits(&self, p: &Proposal, current: &CapturedFrame) -> bool {
        self.permits_with_focus(p, current, focus())
    }

    fn permits_with_focus(&self, p: &Proposal, current: &CapturedFrame, current_focus: u64) -> bool {
        let a = &self.frame.meta;
        let b = &current.meta;
        if a.display_id != b.display_id || a.crop != b.crop {
            return false;
        }
        match p.action {
            ActionKind::Click { at }
            | ActionKind::DoubleClick { at }
            | ActionKind::Scroll { at: Some(at), .. } => {
                let expected = owner(&self.windows, at);
                if expected.is_none() || expected != owner(&windows(), at) {
                    return false;
                }
                unchanged(&self.frame, current, at)
            }
            ActionKind::TypeText { .. }
            | ActionKind::KeyChord { .. }
            | ActionKind::Scroll { .. } => {
                if p.effect.requires_consent() {
                    self.focus != 0 && current_focus != 0 && self.focus == current_focus
                } else {
                    self.focus == 0 || current_focus == 0 || self.focus == current_focus
                }
            }
            _ => true,
        }
    }
}
#[derive(Default)]
pub struct WorkingSet {
    pub task: Option<String>,
    pub notes: String,
    frames: VecDeque<(String, Observation)>,
    pub live: Option<String>,
    consent: Option<(String, Observation)>,
}
impl WorkingSet {
    pub fn insert(&mut self, id: String, obs: Observation) {
        if self.frames.len() >= 4 {
            self.frames.pop_front();
        }
        self.frames.push_back((id, obs))
    }
    pub fn live_id(&self, epoch: u64, display: u32) -> Option<String> {
        let id = self.live.as_ref()?;
        (id.starts_with(&format!("shared-{epoch}-"))
            && self.get(id)?.frame.meta.display_id == display)
            .then(|| id.clone())
    }
    /// Resolves a model-supplied `observation_id` against the recent shared-frame
    /// window for `(epoch, display)`. Accepts any frame still retained in the ring
    /// buffer (not only the single newest 1 FPS tick) so in-flight tool calls do
    /// not fail spuriously when the live stream advances while the model responds.
    pub fn resolve_shared(
        &self,
        epoch: u64,
        display: u32,
        requested: Option<&str>,
    ) -> Option<(gemdive_core::Rect, String)> {
        let prefix = format!("shared-{epoch}-");
        if let Some(req) = requested {
            if req.starts_with(&prefix) {
                if let Some(obs) = self.get(req) {
                    if obs.frame.meta.display_id == display {
                        return Some((obs.frame.meta.crop, req.to_owned()));
                    }
                }
            }
        }
        None
    }
    pub fn retain_consent(&mut self, id: Option<&str>) {
        self.consent = id.and_then(|key| self.get(key).map(|o| (key.to_owned(), o)));
    }
    pub fn get(&self, id: &str) -> Option<Observation> {
        if let Some((key, obs)) = &self.consent {
            if key == id {
                return Some(obs.clone());
            }
        }
        self.frames
            .iter()
            .rev()
            .find(|(key, _)| key == id)
            .map(|(_, v)| v.clone())
    }
    pub fn note(&mut self, text: &str, replace: bool) -> bool {
        if text.trim().is_empty()
            || text.chars().count() > 600
            || !replace && self.notes.chars().count() + text.chars().count() + 1 > 6000
        {
            return false;
        }
        if replace {
            self.notes.clear()
        }
        self.notes.push_str(text);
        self.notes.push('\n');
        true
    }
}

/// Capture on a blocking worker. Allow one extra settling interval for animation,
/// falling back to the latest captured frame if live UI animations (such as a
/// Chrome loading spinner or blinking caret) prevent two byte-identical frames.
pub async fn settled(display: Option<u32>, id: String) -> Option<Observation> {
    tokio::task::spawn_blocking(move || {
        let mut last = None;
        let mut latest_frame = None;
        for i in 0..4 {
            if gemdive_input::is_secure_event_input_enabled()
                || !gemdive_input::is_screen_recording_granted()
            {
                return None;
            }
            let frame =
                gemdive_capture::capture_display(display, format!("{id}-{i}"), crate::now_ms())
                    .ok()?;
            let hash = frame.content_hash();
            if last == Some(hash) {
                return Some(Observation::new(Arc::new(frame)));
            }
            last = Some(hash);
            latest_frame = Some(frame);
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        latest_frame.map(|frame| Observation::new(Arc::new(frame)))
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gemdive_capture::FrameMeta;
    use gemdive_core::Rect;
    fn frame(width: u32, color: u8) -> CapturedFrame {
        CapturedFrame::new(
            FrameMeta {
                frame_id: "fake".into(),
                captured_at_ms: 0,
                display_id: 7,
                crop: Rect {
                    x: -64.,
                    y: 0.,
                    width: 64.,
                    height: 64.,
                },
                scale: width as f64 / 64.,
            },
            width,
            width,
            Arc::new(vec![color; (width * width * 4) as usize]),
        )
    }
    #[test]
    fn retina_patch_and_window_occlusion() {
        let p = Point { x: -60., y: 5. };
        assert!(unchanged(&frame(64, 80), &frame(128, 81), p));
        assert!(!unchanged(&frame(64, 80), &frame(128, 190), p));
        let window = Window {
            x: -64.,
            y: 0.,
            w: 64.,
            h: 64.,
            owner: 1,
        };
        assert_eq!(owner(&[Window { owner: 2, ..window }, window], p), Some(2));
        assert_eq!(owner(&[window], p), Some(1));
    }
    #[test]
    fn bounded_notes_and_eviction() {
        let mut store = WorkingSet::default();
        assert!(store.note("text", false));
        assert!(!store.note(&"x".repeat(601), false));
        assert!(store.note("summary", true));
        assert_eq!(store.notes, "summary\n");
        for i in 0..5 {
            store.insert(
                i.to_string(),
                Observation {
                    frame: Arc::new(frame(64, 0)),
                    windows: vec![],
                    focus: 0,
                },
            );
        }
        assert!(store.get("0").is_none());
        let id = "shared-8-1".to_owned();
        store.insert(id.clone(), store.get("4").unwrap());
        store.live = Some(id.clone());
        assert_eq!(store.live_id(8, 7), Some(id.clone()));
        assert!(store.live_id(9, 7).is_none());
        assert!(store.live_id(8, 2).is_none());
        store.retain_consent(Some(&id));
        for i in 10..16 {
            store.insert(i.to_string(), store.get(&id).unwrap());
        }
        assert!(store.get(&id).is_some());
        store.retain_consent(None);
        assert!(store.get(&id).is_none());
    }

    #[test]
    fn focus_zero_tolerance_for_routine_actions_and_strict_for_consent() {
        use gemdive_core::EffectKind;
        let f = Arc::new(frame(64, 50));
        let make_prop = |effect: EffectKind| Proposal {
            task_id: "t1".into(),
            revision: 1,
            epoch: 1,
            step_id: "s1".into(),
            observation_id: "obs1".into(),
            label: "Type URL".into(),
            target: None,
            action: ActionKind::TypeText {
                text: "https://example.com".into(),
            },
            effect,
            expected_result: "URL typed".into(),
        };
        let obs_zero = Observation {
            frame: Arc::clone(&f),
            windows: vec![],
            focus: 0,
        };
        let obs_chrome = Observation {
            frame: Arc::clone(&f),
            windows: vec![],
            focus: 42,
        };
        let routine = make_prop(EffectKind::Edit);
        let sensitive = make_prop(EffectKind::Send);

        // Chrome/Electron frequently reports focus=0; routine actions must not be rejected.
        assert!(obs_zero.permits_with_focus(&routine, &f, 0));
        assert!(obs_zero.permits_with_focus(&routine, &f, 42));
        assert!(obs_chrome.permits_with_focus(&routine, &f, 0));
        assert!(obs_chrome.permits_with_focus(&routine, &f, 42));
        // Positive mismatch between two known apps still fails for safety.
        assert!(!obs_chrome.permits_with_focus(&routine, &f, 99));

        // Consent-gated actions remain strict: require matching non-zero focus.
        assert!(!obs_zero.permits_with_focus(&sensitive, &f, 0));
        assert!(!obs_chrome.permits_with_focus(&sensitive, &f, 0));
        assert!(!obs_chrome.permits_with_focus(&sensitive, &f, 99));
        assert!(obs_chrome.permits_with_focus(&sensitive, &f, 42));
    }

    #[test]
    fn resolve_shared_accepts_recent_retained_frames_after_live_tick_advances() {
        let mut store = WorkingSet::default();
        let obs1 = Observation {
            frame: Arc::new(frame(64, 10)),
            windows: vec![],
            focus: 0,
        };
        let obs2 = Observation {
            frame: Arc::new(frame(64, 20)),
            windows: vec![],
            focus: 0,
        };
        store.insert("shared-8-1".into(), obs1);
        store.insert("shared-8-2".into(), obs2);
        store.live = Some("shared-8-2".into());

        // Frame shared-8-1 is still in the 4-frame window on epoch 8, display 7.
        assert_eq!(
            store.resolve_shared(8, 7, Some("shared-8-1")).map(|(_, id)| id),
            Some("shared-8-1".to_string())
        );
        // Wrong epoch or wrong display is rejected.
        assert!(store.resolve_shared(9, 7, Some("shared-8-1")).is_none());
        assert!(store.resolve_shared(8, 2, Some("shared-8-1")).is_none());
        // Missing or evicted ID is rejected.
        assert!(store.resolve_shared(8, 7, Some("shared-8-99")).is_none());
        assert!(store.resolve_shared(8, 7, None).is_none());
    }
}
