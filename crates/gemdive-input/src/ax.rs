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

/// Extracts a concise expected target name from an action label such as
/// `Click "New Game"` or `Press the Submit button`.
pub fn extract_target_label(label: &str) -> Option<String> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return None;
    }
    for (open, close) in [('“', '”'), ('"', '"'), ('\'', '\'')] {
        if let Some(start) = trimmed.find(open) {
            let rest = &trimmed[start + open.len_utf8()..];
            if let Some(end) = rest.find(close) {
                let quoted = rest[..end].trim();
                if quoted.len() >= 2 {
                    return Some(quoted.to_ascii_lowercase());
                }
            }
        }
    }
    let mut lower = trimmed.to_ascii_lowercase();
    for prefix in [
        "double-click ",
        "double click ",
        "click on ",
        "click ",
        "press ",
        "tap ",
        "select ",
        "hit ",
        "open ",
    ] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            lower = rest.trim().to_string();
            break;
        }
    }
    for article in ["the ", "a ", "an "] {
        if let Some(rest) = lower.strip_prefix(article) {
            lower = rest.trim().to_string();
            break;
        }
    }
    for suffix in [" button", " link", " tab", " icon", " tile", " checkbox", " field"] {
        if let Some(rest) = lower.strip_suffix(suffix) {
            lower = rest.trim().to_string();
            break;
        }
    }
    if lower.len() < 2
        || matches!(
            lower.as_str(),
            "it" | "here" | "there" | "screen" | "target" | "action" | "control"
        )
    {
        return None;
    }
    Some(lower)
}

fn is_compact_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "AXButton"
            | "AXLink"
            | "AXTextField"
            | "AXCheckBox"
            | "AXRadioButton"
            | "AXPopUpButton"
            | "AXMenuItem"
            | "AXTab"
    )
}

/// Pure helper selecting a snapped control center from candidate `(direct_hit, role, title, rect)`
/// entries so small model grounding drift (e.g. clicking a few pixels above a button)
/// lands squarely in the center of the intended compact control.
pub fn choose_snap_target(
    pt: Point,
    label: &str,
    candidates: &[(bool, Option<String>, Option<String>, Rect)],
) -> Option<Point> {
    const MAX_W: f64 = 420.0;
    const MAX_H: f64 = 120.0;
    const MAX_SNAP_DIST: f64 = 48.0;
    let wanted = extract_target_label(label);

    let mut best: Option<(u8, f64, Point)> = None;
    for (direct, role, title, rect) in candidates {
        if rect.width > MAX_W || rect.height > MAX_H || rect.width < 8.0 || rect.height < 8.0 {
            continue;
        }
        let Some(role_str) = role.as_deref() else {
            continue;
        };
        if !is_compact_interactive_role(role_str) {
            continue;
        }
        let center = rect.center();
        let dist = (center.x - pt.x).hypot(center.y - pt.y);
        if dist > MAX_SNAP_DIST {
            continue;
        }
        let title_lower = title
            .as_deref()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty());
        let label_match = match (&wanted, &title_lower) {
            (Some(w), Some(t)) => t == w || t.contains(w.as_str()) || w.contains(t.as_str()),
            _ => false,
        };
        let tier = if *direct && label_match {
            0
        } else if !*direct && label_match {
            1
        } else if *direct && (wanted.is_none() || title_lower.is_none()) {
            2
        } else {
            continue;
        };
        if best.is_none_or(|(bt, bd, _)| (tier, dist) < (bt, bd)) {
            best = Some((tier, dist, center));
        }
    }
    best.map(|(_, _, c)| c)
}

/// Refines a click point `pt` using fast macOS Accessibility hit-testing (at `pt`
/// plus tiny vertical offsets when `label` names a specific control), returning
/// the exact center of the matching compact interactive control if found.
pub fn snap_point_to_control(pt: Point, label: &str) -> Option<Point> {
    if !crate::is_accessibility_trusted() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let label_owned = label.to_string();
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new()
            .name("gemdive-ax-snap".into())
            .spawn(move || {
                let mut hits = Vec::new();
                if let Some((id, rect)) = macos::element_at_with_rect(pt) {
                    hits.push((true, id.role, id.title, rect));
                }
                if extract_target_label(&label_owned).is_some() {
                    // Check small vertical/horizontal offsets around `pt` (biased slightly
                    // downward since vision grounding often lands just above a button).
                    for (dx, dy) in [(0.0, 10.0), (0.0, 20.0), (0.0, 32.0), (0.0, -10.0)] {
                        let probe = Point {
                            x: pt.x + dx,
                            y: pt.y + dy,
                        };
                        if let Some((id, rect)) = macos::element_at_with_rect(probe) {
                            hits.push((false, id.role, id.title, rect));
                        }
                    }
                }
                let _ = tx.send(choose_snap_target(pt, &label_owned, &hits));
            });
        rx.recv_timeout(Duration::from_millis(AX_POINT_PROBE_TIMEOUT_MS))
            .ok()
            .flatten()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (pt, label);
        None
    }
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

/// Returns `true` only when `pid` is a valid positive PID belonging to another
/// process (never our own PID, since querying our own AppKit/WKWebView
/// `AXUIElement` from a background thread traps on macOS main-thread assertions).
pub(crate) fn is_external_pid(pid: i32, self_pid: u32) -> bool {
    pid > 0 && (pid as u32) != self_pid
}

/// Picks the frontmost normal (`layer == 0`, non-system-chrome) external app PID
/// as a safe fallback when GemDive's own floating dock/panel momentarily holds focus.
pub(crate) fn pick_topmost_external_app_pid(
    windows: &[crate::desktop::VisibleWindow],
    self_pid: u32,
) -> Option<i32> {
    windows
        .iter()
        .find(|w| w.pid != 0 && w.pid != self_pid && crate::desktop::is_normal_app_window(w))
        .map(|w| w.pid as i32)
}

/// Builds a deduplicated, front-to-back ordered list of candidate external PIDs
/// to hit-test at `pt` via `AXUIElementCreateApplication` +
/// `AXUIElementCopyElementAtPosition`.
///
/// - Never includes `0` or `self_pid` (eliminates background AppKit/WKWebView traps).
/// - Skips macOS non-interactive shields (`Wallpaper`, `WindowManager`, etc.) and
///   full-display `Dock` dimmer overlays (`layer == 20`) so real app windows
///   underneath are still probed.
/// - Maps hits on the `"Window Server"` layer-24 menu bar strip to the frontmost
///   external app + `Control Center` / `SystemUIServer` so menu items resolve.
/// - Falls back to Finder's PID on bare desktop so `is_wallpaper_click` can still
///   identify labeled desktop icons safely.
pub(crate) fn candidate_external_pids_at(
    pt: Point,
    windows: &[crate::desktop::VisibleWindow],
    self_pid: u32,
    finder_pid: Option<u32>,
) -> Vec<i32> {
    let mut out: Vec<i32> = Vec::new();
    let push_unique = |out: &mut Vec<i32>, pid: u32| {
        if pid != 0 && pid != self_pid {
            let pid_i32 = pid as i32;
            if !out.contains(&pid_i32) {
                out.push(pid_i32);
            }
        }
    };

    for w in windows {
        if w.pid == 0
            || w.pid == self_pid
            || w.layer < 0
            || w.layer > 1000
            || w.bounds.width < 4.0
            || w.bounds.height < 4.0
            || !w.bounds.contains(pt)
        {
            continue;
        }
        if crate::desktop::is_non_interactive_owner(&w.owner) {
            continue;
        }
        // Ignore full-display Dock dimmer/backdrop layers while keeping the actual Dock bar.
        if w.owner.eq_ignore_ascii_case("Dock")
            && w.bounds.width >= 900.0
            && w.bounds.height >= 500.0
        {
            continue;
        }
        if w.owner.eq_ignore_ascii_case("Window Server") {
            // Menu bar strip (layer 24): menus live on the frontmost app or
            // Control Center / SystemUIServer, never on WindowServer itself.
            if w.layer == 24 && w.bounds.height <= 64.0 {
                if let Some(front) = pick_topmost_external_app_pid(windows, self_pid) {
                    push_unique(&mut out, front as u32);
                }
                for menu_owner in ["Control Center", "SystemUIServer"] {
                    if let Some(mw) = windows
                        .iter()
                        .find(|cand| cand.owner.eq_ignore_ascii_case(menu_owner))
                    {
                        push_unique(&mut out, mw.pid);
                    }
                }
            }
            continue;
        }
        push_unique(&mut out, w.pid);
    }

    if out.is_empty() {
        if let Some(fpid) = finder_pid {
            push_unique(&mut out, fpid);
        }
    }
    out
}

#[cfg(target_os = "macos")]
mod macos {
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::ptr;

    use core_foundation::array::{CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef};
    use core_foundation::base::{CFGetTypeID, CFRelease, CFRetain, CFTypeID, CFTypeRef, TCFType};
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
        fn AXUIElementGetTypeID() -> CFTypeID;
        fn AXValueGetTypeID() -> CFTypeID;
        fn AXUIElementCreateSystemWide() -> AXUIElementRef;
        fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
        fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut i32) -> AXError;
        fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout_in_seconds: f32) -> AXError;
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

    fn is_ax_element(val: CFTypeRef) -> bool {
        !val.is_null() && unsafe { CFGetTypeID(val) == AXUIElementGetTypeID() }
    }

    /// Fail-closed guard: returns `true` if `el` belongs to our own process or
    /// its PID cannot be determined. Background threads MUST NEVER query AX
    /// attributes on our own AppKit/WKWebView elements.
    fn is_self_or_unknown_pid(el: AXUIElementRef) -> bool {
        let mut pid: i32 = 0;
        let err = unsafe { AXUIElementGetPid(el, &mut pid) };
        err != K_AX_ERROR_SUCCESS || !super::is_external_pid(pid, std::process::id())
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
        let ax_val_tid = unsafe { AXValueGetTypeID() };
        let pos_val = copy_attr(el, "AXPosition")?;
        if unsafe { CFGetTypeID(pos_val) } != ax_val_tid {
            unsafe { CFRelease(pos_val) };
            return None;
        }
        let mut pt = CGPoint::new(0.0, 0.0);
        let ok_pos =
            unsafe { AXValueGetValue(pos_val, K_AX_VALUE_CGPOINT_TYPE, (&mut pt as *mut CGPoint).cast()) };
        unsafe { CFRelease(pos_val) };
        if !ok_pos {
            return None;
        }
        let size_val = copy_attr(el, "AXSize")?;
        if unsafe { CFGetTypeID(size_val) } != ax_val_tid {
            unsafe { CFRelease(size_val) };
            return None;
        }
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
        unsafe { AXUIElementSetMessagingTimeout(sys, 0.15) };
        let focused_app = copy_attr(sys, "AXFocusedApplication");
        unsafe { CFRelease(sys as CFTypeRef) };

        let app: AXUIElementRef = match focused_app {
            Some(a) if is_ax_element(a) && !is_self_or_unknown_pid(a as AXUIElementRef) => {
                a as AXUIElementRef
            }
            other => {
                // Focused app is GemDive itself (e.g. right after clicking Approve
                // on the floating dock) or unavailable. NEVER walk our own WKWebView
                // on a background thread; fall back to the topmost visible external
                // normal app window instead.
                if let Some(a) = other {
                    unsafe { CFRelease(a) };
                }
                let windows = crate::desktop::list_visible_windows();
                let Some(ext_pid) =
                    super::pick_topmost_external_app_pid(&windows, std::process::id())
                else {
                    return out;
                };
                let ext_app = unsafe { AXUIElementCreateApplication(ext_pid) };
                if ext_app.is_null() || is_self_or_unknown_pid(ext_app) {
                    if !ext_app.is_null() {
                        unsafe { CFRelease(ext_app as CFTypeRef) };
                    }
                    return out;
                }
                ext_app
            }
        };

        unsafe { AXUIElementSetMessagingTimeout(app, 0.15) };
        let Some(win) = copy_attr(app, "AXFocusedWindow")
            .or_else(|| copy_attr(app, "AXMainWindow"))
        else {
            unsafe { CFRelease(app as CFTypeRef) };
            return out;
        };
        unsafe { CFRelease(app as CFTypeRef) };
        if !is_ax_element(win) || is_self_or_unknown_pid(win as AXUIElementRef) {
            unsafe { CFRelease(win) };
            return out;
        }
        unsafe { AXUIElementSetMessagingTimeout(win as AXUIElementRef, 0.15) };

        let mut queue = VecDeque::new();
        queue.push_back(win);
        let mut visited = 0usize;
        const MAX_VISITED: usize = 300;

        while let Some(node) = queue.pop_front() {
            visited += 1;
            let el = node as AXUIElementRef;
            if is_self_or_unknown_pid(el) {
                unsafe { CFRelease(node) };
                continue;
            }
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
                    if unsafe { CFGetTypeID(children) == CFArrayGetTypeID() } {
                        let arr = children as CFArrayRef;
                        let count = unsafe { CFArrayGetCount(arr) };
                        for i in 0..count {
                            let child = unsafe { CFArrayGetValueAtIndex(arr, i) };
                            if is_ax_element(child) {
                                unsafe { CFRetain(child) };
                                queue.push_back(child);
                            }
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

    fn copy_external_element_at(pt: Point, timeout_secs: f32) -> Option<AXUIElementRef> {
        // Resolve ordered external candidate processes via thread-safe CGWindowList
        // and query those applications' AXUIElements directly — never hit-test the
        // system-wide AX element on a background thread where it could hit GemDive's
        // own WKWebView/NSWindow in-process and trigger a main-thread trap.
        let windows = crate::desktop::list_visible_windows();
        let finder = crate::desktop::finder_pid();
        let candidates =
            super::candidate_external_pids_at(pt, &windows, std::process::id(), finder);
        for owner_pid in candidates.into_iter().take(4) {
            let app = unsafe { AXUIElementCreateApplication(owner_pid) };
            if app.is_null() || is_self_or_unknown_pid(app) {
                if !app.is_null() {
                    unsafe { CFRelease(app as CFTypeRef) };
                }
                continue;
            }
            unsafe { AXUIElementSetMessagingTimeout(app, timeout_secs) };
            let mut el: AXUIElementRef = ptr::null_mut();
            let err =
                unsafe { AXUIElementCopyElementAtPosition(app, pt.x as f32, pt.y as f32, &mut el) };
            unsafe { CFRelease(app as CFTypeRef) };
            if err == K_AX_ERROR_SUCCESS
                && is_ax_element(el as CFTypeRef)
                && !is_self_or_unknown_pid(el)
            {
                unsafe { AXUIElementSetMessagingTimeout(el, timeout_secs) };
                return Some(el);
            }
            if !el.is_null() {
                unsafe { CFRelease(el as CFTypeRef) };
            }
        }
        None
    }

    pub fn element_at(pt: Point) -> Option<AxIdentity> {
        let el = copy_external_element_at(pt, 0.08)?;
        let identity = AxIdentity {
            role: copy_string_attr(el, "AXRole"),
            title: copy_string_attr(el, "AXTitle").or_else(|| copy_string_attr(el, "AXDescription")),
        };
        unsafe { CFRelease(el as CFTypeRef) };
        Some(identity)
    }

    pub fn element_at_with_rect(pt: Point) -> Option<(AxIdentity, Rect)> {
        let el = copy_external_element_at(pt, 0.06)?;
        let identity = AxIdentity {
            role: copy_string_attr(el, "AXRole"),
            title: copy_string_attr(el, "AXTitle").or_else(|| copy_string_attr(el, "AXDescription")),
        };
        let rect = copy_rect(el);
        unsafe { CFRelease(el as CFTypeRef) };
        rect.map(|r| (identity, r))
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

    #[test]
    fn snaps_click_above_matching_button_to_center_and_ignores_huge_containers() {
        let btn = Rect { x: 200.0, y: 120.0, width: 120.0, height: 36.0 };
        let huge = Rect { x: 0.0, y: 0.0, width: 800.0, height: 600.0 };
        let above = Point { x: 260.0, y: 108.0 };
        assert_eq!(extract_target_label("Click the “New Game” button").as_deref(), Some("new game"));
        let snapped = choose_snap_target(
            above,
            "Click New Game",
            &[
                (true, Some("AXButton".into()), Some("New Game".into()), huge),
                (false, Some("AXButton".into()), Some("New Game".into()), btn),
            ],
        );
        assert_eq!(snapped, Some(Point { x: 260.0, y: 138.0 }));
        // Does not jump across to a mismatched button.
        let wrong = choose_snap_target(
            above,
            "Click New Game",
            &[(false, Some("AXButton".into()), Some("Cancel".into()), btn)],
        );
        assert_eq!(wrong, None);
    }

    #[test]
    fn self_process_pid_guards_never_select_own_windows_for_background_ax() {
        use crate::desktop::VisibleWindow;

        assert!(!is_external_pid(0, 500));
        assert!(!is_external_pid(-1, 500));
        assert!(!is_external_pid(500, 500));
        assert!(is_external_pid(777, 500));

        let full = Rect {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 900.0,
        };
        let dock = Rect {
            x: 500.0,
            y: 20.0,
            width: 440.0,
            height: 60.0,
        };
        let chrome = Rect {
            x: 100.0,
            y: 100.0,
            width: 1200.0,
            height: 750.0,
        };
        let windows = vec![
            // GemDive's own full-screen overlay & dock (must always be skipped).
            VisibleWindow {
                id: 1,
                pid: 500,
                owner: "GemDive".into(),
                layer: 25,
                bounds: full,
            },
            VisibleWindow {
                id: 2,
                pid: 500,
                owner: "GemDive".into(),
                layer: 25,
                bounds: dock,
            },
            // macOS menu bar strip (layer 24, Window Server).
            VisibleWindow {
                id: 3,
                pid: 100,
                owner: "Window Server".into(),
                layer: 24,
                bounds: Rect { x: 0.0, y: 0.0, width: 1440.0, height: 25.0 },
            },
            // Full-display Dock dimmer backdrop (layer 20) + non-interactive WindowManager.
            VisibleWindow {
                id: 4,
                pid: 200,
                owner: "Dock".into(),
                layer: 20,
                bounds: full,
            },
            VisibleWindow {
                id: 5,
                pid: 201,
                owner: "WindowManager".into(),
                layer: 0,
                bounds: full,
            },
            // External Chrome window underneath.
            VisibleWindow {
                id: 6,
                pid: 900,
                owner: "Google Chrome".into(),
                layer: 0,
                bounds: chrome,
            },
            // Control Center menu extra.
            VisibleWindow {
                id: 7,
                pid: 300,
                owner: "Control Center".into(),
                layer: 25,
                bounds: Rect { x: 1300.0, y: 0.0, width: 100.0, height: 25.0 },
            },
        ];

        // Chrome underneath full-display Dock dimmer & GemDive overlay is still resolved!
        assert_eq!(
            candidate_external_pids_at(Point { x: 600.0, y: 200.0 }, &windows, 500, Some(400)),
            vec![900]
        );
        // Menu bar strip maps to frontmost external app + Control Center (never WindowServer or self).
        assert_eq!(
            candidate_external_pids_at(Point { x: 200.0, y: 12.0 }, &windows, 500, Some(400)),
            vec![900, 300]
        );
        // Bare desktop (outside Chrome & menu bar) falls back to Finder PID for desktop icons.
        assert_eq!(
            candidate_external_pids_at(Point { x: 20.0, y: 400.0 }, &windows, 500, Some(400)),
            vec![400]
        );
        // Topmost external normal app skips GemDive & WindowManager chrome and picks Chrome.
        assert_eq!(pick_topmost_external_app_pid(&windows, 500), Some(900));
    }
}
