use std::sync::{Arc, Mutex};
use std::time::Duration;

use gemdive_core::{ActionKind, Point, StopLatch};
use thiserror::Error;

/// Magic marker stored in `CGEventField::EVENT_SOURCE_USER_DATA` on every
/// injected event so `TakeoverMonitor` distinguishes agent input from physical
/// user mouse/keyboard input.
pub const AGENT_EVENT_TAG: i64 = 0x4745_4D44_4956_4501;

/// Maximum UTF-8 characters sent per `TypeText` chunk so long typing can be
/// interrupted within a few milliseconds.
const TYPE_CHUNK_CHARS: usize = 6;

#[derive(Debug, Error)]
pub enum InputError {
    #[error("input gate closed or epoch {expected} is stale")]
    GateClosed { expected: u64 },
    #[error("accessibility permission is not granted")]
    PermissionDenied,
    #[error("failed to create OS input event: {0}")]
    EventCreation(&'static str),
    #[error("global event tap unavailable (grant Accessibility permission)")]
    EventTapUnavailable,
    #[error("unsupported platform or action: {0}")]
    Unsupported(&'static str),
}

#[derive(Debug, Default)]
struct HeldInput {
    left_button: bool,
    keycodes: Vec<u16>,
}

/// Sole local OS input authority. Every emitted event is tagged with
/// `AGENT_EVENT_TAG` and gated on `StopLatch::allows(epoch)`.
#[derive(Clone)]
pub struct InputDriver {
    latch: StopLatch,
    held: Arc<Mutex<HeldInput>>,
}

impl InputDriver {
    pub fn new(latch: StopLatch) -> Self {
        Self {
            latch,
            held: Arc::new(Mutex::new(HeldInput::default())),
        }
    }

    pub fn latch(&self) -> &StopLatch {
        &self.latch
    }

    fn ensure_open(&self, epoch: u64) -> Result<(), InputError> {
        if !self.latch.allows(epoch) {
            return Err(InputError::GateClosed { expected: epoch });
        }
        Ok(())
    }

    /// Executes a single `ActionKind` strictly under `epoch`.
    pub fn execute(&self, epoch: u64, action: &ActionKind) -> Result<(), InputError> {
        self.ensure_open(epoch)?;
        if !crate::check_permissions().accessibility {
            return Err(InputError::PermissionDenied);
        }
        match action {
            ActionKind::Move { to } => self.move_to(epoch, *to),
            ActionKind::Click { at } => self.click(epoch, *at),
            ActionKind::DoubleClick { at } => {
                self.click(epoch, *at)?;
                std::thread::sleep(Duration::from_millis(45));
                self.click(epoch, *at)
            }
            ActionKind::Scroll { dx, dy } => self.scroll(epoch, *dx, *dy),
            ActionKind::TypeText { text } => self.type_text(epoch, text),
            ActionKind::Wait { ms } => {
                let mut remaining = *ms;
                while remaining > 0 {
                    self.ensure_open(epoch)?;
                    let slice = remaining.min(15);
                    std::thread::sleep(Duration::from_millis(slice));
                    remaining -= slice;
                }
                Ok(())
            }
            ActionKind::KeyChord { key, modifiers } => self.key_chord(epoch, key, modifiers),
        }
    }

    /// Releases only mouse buttons and keys currently held by this driver.
    pub fn release_held(&self) {
        let (was_left, keys) = {
            let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            let left = std::mem::take(&mut held.left_button);
            let keys = std::mem::take(&mut held.keycodes);
            (left, keys)
        };

        #[cfg(target_os = "macos")]
        {
            if was_left {
                let loc = macos::current_cursor_location().unwrap_or_default();
                let _ = macos::post_mouse(
                    core_graphics::event::CGEventType::LeftMouseUp,
                    loc,
                );
            }
            for code in keys {
                let _ = macos::post_key(code, false, None);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (was_left, keys);
        }
    }

    pub fn move_to(&self, epoch: u64, to: Point) -> Result<(), InputError> {
        self.ensure_open(epoch)?;
        #[cfg(target_os = "macos")]
        {
            macos::post_mouse(core_graphics::event::CGEventType::MouseMoved, to)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = to;
            Err(InputError::Unsupported("macOS only in Milestone 1"))
        }
    }

    pub fn click(&self, epoch: u64, at: Point) -> Result<(), InputError> {
        self.move_to(epoch, at)?;
        // Brief hover settle (15 ms, matching Opensky pointer borrow) then re-check latch.
        std::thread::sleep(Duration::from_millis(15));
        self.ensure_open(epoch)?;

        #[cfg(target_os = "macos")]
        {
            {
                let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
                held.left_button = true;
            }
            let down = macos::post_mouse(core_graphics::event::CGEventType::LeftMouseDown, at);
            if down.is_err() {
                let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
                held.left_button = false;
                return down;
            }
            std::thread::sleep(Duration::from_millis(20));
            let up = macos::post_mouse(core_graphics::event::CGEventType::LeftMouseUp, at);
            {
                let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
                held.left_button = false;
            }
            up
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(InputError::Unsupported("macOS only in Milestone 1"))
        }
    }

    pub fn scroll(&self, epoch: u64, dx: i32, dy: i32) -> Result<(), InputError> {
        self.ensure_open(epoch)?;
        #[cfg(target_os = "macos")]
        {
            macos::post_scroll(dx, dy)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (dx, dy);
            Err(InputError::Unsupported("macOS only in Milestone 1"))
        }
    }

    /// Splits text into short interruptible chunks and checks `StopLatch` before each.
    pub fn type_text(&self, epoch: u64, text: &str) -> Result<(), InputError> {
        let chars: Vec<char> = text.chars().collect();
        for chunk in chars.chunks(TYPE_CHUNK_CHARS) {
            self.ensure_open(epoch)?;
            let slice: String = chunk.iter().collect();
            #[cfg(target_os = "macos")]
            {
                macos::post_unicode_string(&slice)?;
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = slice;
                return Err(InputError::Unsupported("macOS only in Milestone 1"));
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        Ok(())
    }

    /// Sends a single key with optional modifiers (`cmd`, `ctrl`, `alt`, `shift`).
    pub fn key_chord(
        &self,
        epoch: u64,
        key: &str,
        modifiers: &[String],
    ) -> Result<(), InputError> {
        self.ensure_open(epoch)?;
        #[cfg(target_os = "macos")]
        {
            macos::post_key_chord(key, modifiers)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (key, modifiers);
            Err(InputError::Unsupported("macOS only"))
        }
    }

    /// Dev-only proof-of-life: nudges the cursor slightly in a small triangle
    /// and returns to its starting position without clicking or typing.
    pub fn proof_of_life_nudge(&self, epoch: u64) -> Result<(), InputError> {
        self.ensure_open(epoch)?;
        if !crate::check_permissions().accessibility {
            return Err(InputError::PermissionDenied);
        }
        #[cfg(target_os = "macos")]
        {
            let start = macos::current_cursor_location()
                .ok_or(InputError::EventCreation("current cursor location"))?;
            let waypoints = [
                Point {
                    x: start.x + 28.0,
                    y: start.y,
                },
                Point {
                    x: start.x + 14.0,
                    y: start.y + 24.0,
                },
                start,
            ];
            for pt in waypoints {
                self.move_to(epoch, pt)?;
                std::thread::sleep(Duration::from_millis(90));
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(InputError::Unsupported("macOS only in Milestone 1"))
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use core_graphics::event::{
        CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
        ScrollEventUnit,
    };
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;
    use gemdive_core::Point;

    use super::{InputError, AGENT_EVENT_TAG};

    fn source() -> Result<CGEventSource, InputError> {
        CGEventSource::new(CGEventSourceStateID::Private)
            .map_err(|_| InputError::EventCreation("CGEventSource"))
    }

    fn tag(ev: &CGEvent) {
        ev.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, AGENT_EVENT_TAG);
    }

    pub fn current_cursor_location() -> Option<Point> {
        let src = CGEventSource::new(CGEventSourceStateID::CombinedSessionState).ok()?;
        let ev = CGEvent::new(src).ok()?;
        let p = ev.location();
        Some(Point { x: p.x, y: p.y })
    }

    pub fn post_mouse(kind: CGEventType, pt: Point) -> Result<(), InputError> {
        let src = source()?;
        let ev = CGEvent::new_mouse_event(src, kind, CGPoint::new(pt.x, pt.y), CGMouseButton::Left)
            .map_err(|_| InputError::EventCreation("mouse"))?;
        tag(&ev);
        ev.post(CGEventTapLocation::HID);
        Ok(())
    }

    pub fn post_scroll(dx: i32, dy: i32) -> Result<(), InputError> {
        let src = source()?;
        let ev = CGEvent::new_scroll_event(src, ScrollEventUnit::PIXEL, 2, dy, dx, 0)
            .map_err(|_| InputError::EventCreation("scroll"))?;
        tag(&ev);
        ev.post(CGEventTapLocation::HID);
        Ok(())
    }

    pub fn post_key(keycode: u16, key_down: bool, text: Option<&str>) -> Result<(), InputError> {
        let src = source()?;
        let ev = CGEvent::new_keyboard_event(src, keycode, key_down)
            .map_err(|_| InputError::EventCreation("keyboard"))?;
        if let Some(s) = text {
            ev.set_string(s);
        }
        tag(&ev);
        ev.post(CGEventTapLocation::HID);
        Ok(())
    }

    pub fn post_unicode_string(text: &str) -> Result<(), InputError> {
        post_key(0, true, Some(text))?;
        post_key(0, false, None)
    }

    pub fn keycode_for(key: &str) -> Option<u16> {
        Some(match key.to_lowercase().as_str() {
            "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7,
            "c" => 8, "v" => 9, "b" => 11, "q" => 12, "w" => 13, "e" => 14, "r" => 15,
            "y" => 16, "t" => 17, "1" => 18, "2" => 19, "3" => 20, "4" => 21, "6" => 22,
            "5" => 23, "=" => 24, "9" => 25, "7" => 26, "-" => 27, "8" => 28, "0" => 29,
            "]" => 30, "o" => 31, "u" => 32, "[" => 33, "i" => 34, "p" => 35,
            "return" | "enter" => 36, "l" => 37, "j" => 38, "k" => 40, "n" => 45, "m" => 46,
            "tab" => 48, "space" => 49, "delete" | "backspace" => 51, "escape" | "esc" => 53,
            "left" => 123, "right" => 124, "down" => 125, "up" => 126,
            _ => return None,
        })
    }

    pub fn post_key_chord(key: &str, modifiers: &[String]) -> Result<(), InputError> {
        let code = keycode_for(key).ok_or(InputError::Unsupported("unknown keycode"))?;
        let mut flags = CGEventFlags::CGEventFlagNull;
        for m in modifiers {
            match m.to_lowercase().as_str() {
                "cmd" | "command" | "meta" => flags |= CGEventFlags::CGEventFlagCommand,
                "ctrl" | "control" => flags |= CGEventFlags::CGEventFlagControl,
                "alt" | "option" | "opt" => flags |= CGEventFlags::CGEventFlagAlternate,
                "shift" => flags |= CGEventFlags::CGEventFlagShift,
                _ => {}
            }
        }
        let src = source()?;
        let down = CGEvent::new_keyboard_event(src.clone(), code, true)
            .map_err(|_| InputError::EventCreation("keyboard down"))?;
        down.set_flags(flags);
        tag(&down);
        down.post(CGEventTapLocation::HID);

        let up = CGEvent::new_keyboard_event(src, code, false)
            .map_err(|_| InputError::EventCreation("keyboard up"))?;
        up.set_flags(flags);
        tag(&up);
        up.post(CGEventTapLocation::HID);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_execution_when_latch_closed_or_stale() {
        let latch = StopLatch::new();
        let driver = InputDriver::new(latch.clone());
        let act = ActionKind::Move {
            to: Point { x: 10.0, y: 10.0 },
        };
        assert!(matches!(
            driver.execute(1, &act),
            Err(InputError::GateClosed { expected: 1 })
        ));
        assert!(latch.open_for_epoch(1));
        assert!(matches!(
            driver.execute(2, &act),
            Err(InputError::GateClosed { expected: 2 })
        ));
        latch.trip();
        assert!(matches!(
            driver.execute(1, &act),
            Err(InputError::GateClosed { expected: 1 })
        ));
    }
}
