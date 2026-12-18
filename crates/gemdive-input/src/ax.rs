use std::sync::mpsc;
use std::time::Duration;

use gemdive_core::{Point, Rect};
use serde::{Deserialize, Serialize};

/// macOS Accessibility tree-walk timeout so slow/hung apps never stall callers.
pub const AX_PROBE_TIMEOUT_MS: u64 = 310;

/// Tighter single-point Accessibility probe timeout (matching Doppio's 60 ms
/// hit-test budget) so routine clicks stay snappy.
pub const AX_POINT_PROBE_TIMEOUT_MS: u64 = 80;

/// Lightweight Accessibility identity returned by `probe_element_at`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AxIdentity {
    pub role: Option<String>,
    pub title: Option<String>,
}

/// Interactive Accessibility control discovered in the frontmost window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxControl {
    pub role: String,
    pub title: String,
    pub rect: Rect,
}

/// Checks whether a probed AX element's title agrees with the expected action
/// label (e.g. `Click “Overdue”` matches title `"Overdue"` and rejects `"Due soon"`).
/// Returns `true` when the element exposes no title (unlabeled custom controls).
pub fn matches_expected(actual: &AxIdentity, expected_label: &str) -> bool {
    let Some(title) = actual.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let lower_title = title.to_lowercase();
    let lower_label = expected_label.to_lowercase();
    if lower_label.contains(&lower_title) || lower_title.contains(&lower_label) {
        return true;
    }
    // Extract quoted substring if present (e.g. `Click “Overdue”` or `Click "Save"`).
    for (open, close) in [('“', '”'), ('"', '"')] {
        if let Some(start) = lower_label.find(open) {
            let rest = &lower_label[start + open.len_utf8()..];
            if let Some(end) = rest.find(close) {
                let quoted = rest[..end].trim();
                if !quoted.is_empty() {
                    return lower_title.contains(quoted) || quoted.contains(&lower_title);
                }
            }
        }
    }
    // Generic labels without a quoted target should not falsely block clicks.
    true
}

/// Walks the frontmost macOS window's Accessibility tree on a detached worker
/// thread (capped by `AX_PROBE_TIMEOUT_MS`) and returns up to `max_controls`
/// labeled interactive controls with valid display-point bounding rects.
pub fn collect_visible_controls(max_controls: usize) -> Vec<AxControl> {
    if max_controls == 0 || !crate::is_accessibility_trusted() {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new()
            .name("gemdive-ax-walk".into())
            .spawn(move || {
                let _ = tx.send(macos::collect_controls(max_controls));
            });
        rx.recv_timeout(Duration::from_millis(AX_PROBE_TIMEOUT_MS))
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Queries the macOS Accessibility element at global display point `pt` on a
/// detached worker thread, returning `None` on timeout or unavailable element.
pub fn probe_element_at(pt: Point) -> Option<AxIdentity> {
    if !crate::is_accessibility_trusted() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new()
            .name("gemdive-ax-probe".into())
            .spawn(move || {
                let _ = tx.send(macos::element_at(pt));
            });
        rx.recv_timeout(Duration::from_millis(AX_POINT_PROBE_TIMEOUT_MS))
            .ok()
            .flatten()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pt;
        None
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::ptr;

    use core_foundation::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
    use core_foundation::base::{CFGetTypeID, CFRelease, CFRetain, CFTypeRef, TCFType};
    use core_foundation::string::CFString;
    use core_graphics::geometry::{CGPoint, CGSize};
    use gemdive_core::{Point, Rect};

    use super::{AxControl, AxIdentity};

    type AXUIElementRef = *mut c_void;
    type AXError = i32;
    const K_AX_ERROR_SUCCESS: AXError = 0;
    const K_AX_VALUE_CGPOINT_TYPE: i32 = 1;
    const K_AX_VALUE_CGSIZE_TYPE: i32 = 2;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXUIElementCreateSystemWide() -> AXUIElementRef;
        fn AXUIElementCopyElementAtPosition(
            application: AXUIElementRef,
            x: f32,
            y: f32,
            element: *mut AXUIElementRef,
        ) -> AXError;
        fn AXUIElementCopyAttributeValue(
            element: AXUIElementRef,
            attribute: CFTypeRef,
            value: *mut CFTypeRef,
        ) -> AXError;
        fn AXValueGetValue(value: CFTypeRef, value_type: i32, value_ptr: *mut c_void) -> bool;
    }

    fn copy_attr(el: AXUIElementRef, name: &str) -> Option<CFTypeRef> {
        let attr = CFString::new(name);
        let mut out: CFTypeRef = ptr::null();
        let err = unsafe { AXUIElementCopyAttributeValue(el, attr.as_CFTypeRef(), &mut out) };
        if err == K_AX_ERROR_SUCCESS && !out.is_null() {
            Some(out)
        } else {
            None
        }
    }

    fn copy_string_attr(el: AXUIElementRef, name: &str) -> Option<String> {
        let out = copy_attr(el, name)?;
        let type_id = unsafe { CFGetTypeID(out) };
        if type_id != CFString::type_id() {
            unsafe { CFRelease(out) };
            return None;
        }
        let s = unsafe { CFString::wrap_under_create_rule(out as _) };
        Some(s.to_string())
    }

    fn copy_rect(el: AXUIElementRef) -> Option<Rect> {
        let pos_val = copy_attr(el, "AXPosition")?;
        let mut pt = CGPoint::new(0.0, 0.0);
        let ok_pos =
            unsafe { AXValueGetValue(pos_val, K_AX_VALUE_CGPOINT_TYPE, (&mut pt as *mut CGPoint).cast()) };
        unsafe { CFRelease(pos_val) };
        if !ok_pos {
            return None;
        }
        let size_val = copy_attr(el, "AXSize")?;
        let mut sz = CGSize::new(0.0, 0.0);
        let ok_sz = unsafe {
            AXValueGetValue(size_val, K_AX_VALUE_CGSIZE_TYPE, (&mut sz as *mut CGSize).cast())
        };
        unsafe { CFRelease(size_val) };
        if !ok_sz || sz.width <= 1.0 || sz.height <= 1.0 {
            return None;
        }
        Some(Rect {
            x: pt.x,
            y: pt.y,
            width: sz.width,
            height: sz.height,
        })
    }

    pub fn collect_controls(max_controls: usize) -> Vec<AxControl> {
        let mut out = Vec::new();
        let sys = unsafe { AXUIElementCreateSystemWide() };
        if sys.is_null() {
            return out;
        }
        let Some(app) = copy_attr(sys, "AXFocusedApplication") else {
            unsafe { CFRelease(sys as CFTypeRef) };
            return out;
        };
        unsafe { CFRelease(sys as CFTypeRef) };
        let Some(win) = copy_attr(app as AXUIElementRef, "AXFocusedWindow") else {
            unsafe { CFRelease(app) };
            return out;
        };
        unsafe { CFRelease(app) };

        let mut queue = VecDeque::new();
        queue.push_back(win);
        let mut visited = 0usize;
        const MAX_VISITED: usize = 300;

        while let Some(node) = queue.pop_front() {
            visited += 1;
            let el = node as AXUIElementRef;
            if let Some(role) = copy_string_attr(el, "AXRole") {
                let interactive = matches!(
                    role.as_str(),
                    "AXButton"
                        | "AXLink"
                        | "AXTextField"
                        | "AXCheckBox"
                        | "AXRadioButton"
                        | "AXPopUpButton"
                        | "AXMenuItem"
                        | "AXTab"
                );
                if interactive {
                    let title = copy_string_attr(el, "AXTitle")
                        .or_else(|| copy_string_attr(el, "AXDescription"))
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    if let (Some(title), Some(rect)) = (title, copy_rect(el)) {
                        out.push(AxControl { role, title, rect });
                        if out.len() >= max_controls {
                            unsafe { CFRelease(node) };
                            break;
                        }
                    }
                }
            }
            if visited < MAX_VISITED {
                if let Some(children) = copy_attr(el, "AXChildren") {
                    let arr = children as CFArrayRef;
                    let count = unsafe { CFArrayGetCount(arr) };
                    for i in 0..count {
                        let child = unsafe { CFArrayGetValueAtIndex(arr, i) };
                        if !child.is_null() {
                            unsafe { CFRetain(child) };
                            queue.push_back(child);
                        }
                    }
                    unsafe { CFRelease(children) };
                }
            }
            unsafe { CFRelease(node) };
        }
        while let Some(rest) = queue.pop_front() {
            unsafe { CFRelease(rest) };
        }
        out
    }

    pub fn element_at(pt: Point) -> Option<AxIdentity> {
        let sys = unsafe { AXUIElementCreateSystemWide() };
        if sys.is_null() {
            return None;
        }
        let mut el: AXUIElementRef = ptr::null_mut();
        let err = unsafe { AXUIElementCopyElementAtPosition(sys, pt.x as f32, pt.y as f32, &mut el) };
        unsafe { CFRelease(sys as CFTypeRef) };
        if err != K_AX_ERROR_SUCCESS || el.is_null() {
            return None;
        }
        let identity = AxIdentity {
            role: copy_string_attr(el, "AXRole"),
            title: copy_string_attr(el, "AXTitle"),
        };
        unsafe { CFRelease(el as CFTypeRef) };
        Some(identity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_expected_label_or_quoted_target() {
        let overdue = AxIdentity {
            role: Some("AXButton".into()),
            title: Some("Overdue".into()),
        };
        let due_soon = AxIdentity {
            role: Some("AXButton".into()),
            title: Some("Due soon".into()),
        };
        let unlabeled = AxIdentity::default();

        assert!(matches_expected(&overdue, "Click “Overdue”"));
        assert!(!matches_expected(&due_soon, "Click “Overdue”"));
        assert!(matches_expected(&unlabeled, "Click “Overdue”"));
    }
}
