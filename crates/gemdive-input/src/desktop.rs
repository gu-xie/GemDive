//! Desktop safety & multi-display window geometry helpers.
//!
//! 1. **Wallpaper-click guard & Show Desktop recovery:** macOS 14+ defaults
//!    "Click wallpaper to reveal desktop" to *Always*. Clicking bare wallpaper
//!    scatters every open window off-screen. We detect bare wallpaper before
//!    clicking (blocking unless the target explicitly asks for the desktop or
//!    hits a desktop icon) and snapshot normal windows around clicks so we can
//!    automatically restore them if Show Desktop triggers anyway.
//! 2. **Simultaneous multi-display awareness:** maps visible normal app windows
//!    (owner names only — never private window titles) to their displays so
//!    GemDive can auto-follow apps launched on another screen and report what
//!    is open on every monitor.

use std::collections::HashMap;

use gemdive_core::{Point, Rect};

/// Lightweight metadata for a visible on-screen window (owner name only, never titles).
#[derive(Debug, Clone, PartialEq)]
pub struct VisibleWindow {
    pub id: u32,
    pub pid: u32,
    pub owner: String,
    pub layer: i32,
    pub bounds: Rect,
}

/// Snapshot of normal (`layer == 0`) app windows occupying the interior of a display.
#[derive(Debug, Clone, PartialEq)]
pub struct DesktopSnapshot {
    pub frontmost_pid: Option<u32>,
    pub display: Rect,
    pub windows: Vec<(u32, Rect)>,
}

const NON_INTERACTIVE_OWNERS: &[&str] = &[
    "loginwindow",
    "Wallpaper",
    "WindowManager",
    "ScreenSaverEngine",
];

const NON_APP_CHROME_OWNERS: &[&str] = &[
    "Window Server",
    "loginwindow",
    "Dock",
    "Wallpaper",
    "WindowManager",
    "ScreenSaverEngine",
    "Control Center",
    "Notification Center",
];

fn intersection_area(a: Rect, b: Rect) -> f64 {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.width).min(b.x + b.width);
    let y2 = (a.y + a.height).min(b.y + b.height);
    if x2 > x1 && y2 > y1 {
        (x2 - x1) * (y2 - y1)
    } else {
        0.0
    }
}

fn inset_rect(r: Rect, margin: f64) -> Rect {
    let m = margin.min(r.width * 0.25).min(r.height * 0.25).max(0.0);
    Rect {
        x: r.x + m,
        y: r.y + m,
        width: (r.width - 2.0 * m).max(1.0),
        height: (r.height - 2.0 * m).max(1.0),
    }
}

pub(crate) fn is_non_interactive_owner(owner: &str) -> bool {
    NON_INTERACTIVE_OWNERS
        .iter()
        .any(|o| o.eq_ignore_ascii_case(owner))
}

pub(crate) fn is_normal_app_window(w: &VisibleWindow) -> bool {
    w.layer == 0
        && w.bounds.width >= 50.0
        && w.bounds.height >= 50.0
        && !w.owner.is_empty()
        && !NON_APP_CHROME_OWNERS.iter().any(|o| o.eq_ignore_ascii_case(&w.owner))
}

/// Returns `true` when the action label or expected result explicitly targets
/// the macOS desktop/wallpaper (so we allow clicking it intentionally).
pub fn is_explicit_desktop_target(label: &str, expected: &str) -> bool {
    for raw in [label, expected] {
        let lower = raw.to_ascii_lowercase();
        for needle in ["desktop", "wallpaper", "finder desktop"] {
            if lower.contains(needle) {
                return true;
            }
        }
    }
    false
}

/// Returns `true` if `pt` lands on a real, clickable window (normal app window,
/// floating panel, menu bar, or Dock bar) rather than bare wallpaper or
/// full-screen compositor/loginwindow shields.
pub fn is_interactive_window_at(
    pt: Point,
    windows: &[VisibleWindow],
    display_bounds: Option<Rect>,
) -> bool {
    let disp_area = display_bounds.map_or(0.0, |d| (d.width * d.height).max(1.0));
    windows.iter().any(|w| {
        if w.layer < 0 || w.layer > 1000 || w.bounds.width < 4.0 || w.bounds.height < 4.0 {
            return false;
        }
        if !w.bounds.contains(pt) {
            return false;
        }
        if NON_INTERACTIVE_OWNERS
            .iter()
            .any(|o| o.eq_ignore_ascii_case(&w.owner))
        {
            return false;
        }
        if w.owner.eq_ignore_ascii_case("Window Server") {
            // Allow the menu bar (layer 24, thin strip at top); ignore full-screen shields.
            return w.layer == 24 && w.bounds.height <= 64.0;
        }
        if w.owner.eq_ignore_ascii_case("Dock") && disp_area > 0.0 {
            // Ignore full-display Dock dimmer/backdrop windows; keep the actual Dock bar.
            let area = w.bounds.width * w.bounds.height;
            if area >= disp_area * 0.85 {
                return false;
            }
        }
        true
    })
}

/// Builds a snapshot of normal app windows intersecting the display interior.
pub fn snapshot_from_windows(
    display: Rect,
    frontmost_pid: Option<u32>,
    windows: &[VisibleWindow],
) -> DesktopSnapshot {
    let interior = inset_rect(display, 24.0);
    let kept = windows
        .iter()
        .filter(|w| is_normal_app_window(w) && intersection_area(w.bounds, interior) >= 400.0)
        .map(|w| (w.id, w.bounds))
        .collect();
    DesktopSnapshot {
        frontmost_pid,
        display,
        windows: kept,
    }
}

/// Returns `true` when comparing `before` and `after` indicates macOS Show
/// Desktop pushed open windows off the display interior in a single click.
pub fn did_trigger_show_desktop(before: &DesktopSnapshot, after: &DesktopSnapshot) -> bool {
    let prev = before.windows.len();
    if prev == 0 {
        return false;
    }
    let now = after.windows.len();
    if now == 0 {
        return true;
    }
    prev >= 2 && now * 5 <= prev
}

/// Groups visible normal app names by the display containing the largest portion
/// of each window, preserving front-to-back order (deduplicated per display).
pub fn apps_by_display(
    displays: &[(u32, Rect)],
    windows: &[VisibleWindow],
) -> HashMap<u32, Vec<String>> {
    let mut map: HashMap<u32, Vec<String>> = HashMap::new();
    for &(id, _) in displays {
        map.entry(id).or_default();
    }
    for w in windows {
        if !is_normal_app_window(w) {
            continue;
        }
        let best = displays
            .iter()
            .map(|&(id, rect)| (id, intersection_area(w.bounds, rect)))
            .filter(|(_, area)| *area > 0.0)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id);
        if let Some(did) = best {
            let entry = map.entry(did).or_default();
            if !entry.iter().any(|existing| existing.eq_ignore_ascii_case(&w.owner)) {
                entry.push(w.owner.clone());
            }
        }
    }
    map
}

fn app_owner_matches(query: &str, owner: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    let o = owner.trim().to_ascii_lowercase();
    if q.is_empty() || o.is_empty() {
        return false;
    }
    if q == o || o.starts_with(&q) || q.starts_with(&o) {
        return true;
    }
    matches!(
        (q.as_str(), o.as_str()),
        ("visual studio code" | "vscode" | "vs code", "code" | "electron")
            | ("google chrome" | "chrome", "google chrome" | "chrome")
            | ("system settings" | "settings", "system settings" | "system preferences")
            | ("iterm" | "iterm2", "iterm2")
    )
}

/// Returns the display ID of the frontmost normal window belonging to `app_name`.
pub fn find_app_display_id(
    app_name: &str,
    displays: &[(u32, Rect)],
    windows: &[VisibleWindow],
) -> Option<u32> {
    for w in windows {
        if !is_normal_app_window(w) || !app_owner_matches(app_name, &w.owner) {
            continue;
        }
        let best = displays
            .iter()
            .map(|&(id, rect)| (id, intersection_area(w.bounds, rect)))
            .filter(|(_, area)| *area > 0.0)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id);
        if best.is_some() {
            return best;
        }
    }
    None
}

/// Returns `true` if macOS "Click wallpaper to reveal desktop" is enabled
/// (defaults to `true` when unset on macOS 14+).
pub fn is_click_wallpaper_to_show_desktop_enabled() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::click_wallpaper_enabled()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Lists visible on-screen windows (excluding desktop elements and GemDive's own PID).
pub fn list_visible_windows() -> Vec<VisibleWindow> {
    #[cfg(target_os = "macos")]
    {
        macos::list_visible_windows()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Returns Finder's PID via pure CoreGraphics window metadata (thread-safe,
/// never touches AppKit/WebKit) so bare-desktop icon hit-testing can target
/// Finder directly instead of calling system-wide `AXUIElementCopyElementAtPosition`.
pub(crate) fn finder_pid() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        macos::finder_pid()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Returns `true` if clicking `pt` would hit bare desktop wallpaper while
/// "Click wallpaper to reveal desktop" is enabled and the target is not
/// explicitly asking for the desktop or a labeled desktop icon.
pub fn is_wallpaper_click(
    pt: Point,
    display_bounds: Option<Rect>,
    label: &str,
    expected: &str,
) -> bool {
    #[cfg(target_os = "macos")]
    {
        if !is_click_wallpaper_to_show_desktop_enabled()
            || is_explicit_desktop_target(label, expected)
        {
            return false;
        }
        let windows = list_visible_windows();
        if is_interactive_window_at(pt, &windows, display_bounds) {
            return false;
        }
        // Allow clicking an actual labeled desktop icon (e.g. a file on the Desktop).
        if let Some(ax) = crate::probe_element_at(pt) {
            let role = ax.role.as_deref().unwrap_or("");
            let title = ax.title.as_deref().unwrap_or("").trim().to_ascii_lowercase();
            let is_icon_role = matches!(role, "AXImage" | "AXStaticText" | "AXGroup" | "AXButton");
            if is_icon_role && !title.is_empty() && title != "desktop" && title != "wallpaper" {
                return false;
            }
        }
        true
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (pt, display_bounds, label, expected);
        false
    }
}

/// Captures a live snapshot of normal app windows on `display` for Show Desktop detection.
pub fn capture_desktop_snapshot(display: Rect) -> DesktopSnapshot {
    #[cfg(target_os = "macos")]
    {
        snapshot_from_windows(display, macos::frontmost_pid(), &list_visible_windows())
    }
    #[cfg(not(target_os = "macos"))]
    {
        DesktopSnapshot {
            frontmost_pid: None,
            display,
            windows: Vec::new(),
        }
    }
}

/// Attempts to exit macOS Show Desktop after an accidental trigger by activating
/// the previously frontmost application (and falling back to a tagged F11 key
/// press if windows remain scattered). Returns `true` if windows returned.
pub fn recover_from_show_desktop(before: &DesktopSnapshot) -> bool {
    #[cfg(target_os = "macos")]
    {
        if let Some(pid) = before.frontmost_pid {
            macos::activate_pid(pid);
            std::thread::sleep(std::time::Duration::from_millis(140));
            let after = capture_desktop_snapshot(before.display);
            if !did_trigger_show_desktop(before, &after) {
                return true;
            }
        }
        // Fallback: default macOS Show Desktop shortcut (F11, keycode 103), tagged
        // with AGENT_EVENT_TAG so our takeover monitor ignores it.
        macos::post_f11_tagged();
        std::thread::sleep(std::time::Duration::from_millis(140));
        let after = capture_desktop_snapshot(before.display);
        !did_trigger_show_desktop(before, &after)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = before;
        false
    }
}

/// Maps visible normal app names by display ID for the given `(display_id, bounds)` list.
pub fn apps_for_display_rects(displays: &[(u32, Rect)]) -> HashMap<u32, Vec<String>> {
    apps_by_display(displays, &list_visible_windows())
}

/// Locates the display ID currently hosting the frontmost window of `app_name`.
pub fn locate_app_display(app_name: &str, displays: &[(u32, Rect)]) -> Option<u32> {
    find_app_display_id(app_name, displays, &list_visible_windows())
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;

    use core_foundation::array::{CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef};
    use core_foundation::base::{CFGetTypeID, CFRelease, CFTypeRef, TCFType};
    use core_foundation::boolean::{CFBoolean, CFBooleanGetTypeID, CFBooleanRef};
    use core_foundation::dictionary::{CFDictionaryGetValueIfPresent, CFDictionaryRef};
    use core_foundation::number::{CFNumber, CFNumberGetTypeID};
    use core_foundation::string::{CFString, CFStringGetTypeID, CFStringRef};
    use core_graphics::display::CGWindowListCopyWindowInfo;
    use core_graphics::event::{CGEvent, CGEventTapLocation, EventField};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGRect;
    use gemdive_core::Rect;
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyClass, AnyObject, Bool};

    use super::VisibleWindow;
    use crate::AGENT_EVENT_TAG;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFPreferencesCopyAppValue(key: CFStringRef, application_id: CFStringRef) -> CFTypeRef;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGRectMakeWithDictionaryRepresentation(
            dict: CFDictionaryRef,
            rect: *mut CGRect,
        ) -> bool;
    }

    pub fn click_wallpaper_enabled() -> bool {
        let key = CFString::new("EnableStandardClickToShowDesktop");
        let app = CFString::new("com.apple.WindowManager");
        let val = unsafe { CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), app.as_concrete_TypeRef()) };
        if val.is_null() {
            // macOS 14+ defaults "Click wallpaper to reveal desktop" to Always.
            return true;
        }
        let tid = unsafe { CFGetTypeID(val) };
        let enabled = if tid == unsafe { CFBooleanGetTypeID() } {
            let b = unsafe { CFBoolean::wrap_under_get_rule(val as CFBooleanRef) };
            bool::from(b)
        } else if tid == unsafe { CFNumberGetTypeID() } {
            let num = unsafe { CFNumber::wrap_under_get_rule(val as _) };
            num.to_i64().is_none_or(|n| n != 0)
        } else {
            true
        };
        unsafe { CFRelease(val) };
        enabled
    }

    fn dict_get(dict: CFDictionaryRef, key: &str) -> Option<CFTypeRef> {
        let k = CFString::new(key);
        let mut out: *const c_void = std::ptr::null();
        let ok = unsafe {
            CFDictionaryGetValueIfPresent(dict, k.as_concrete_TypeRef().cast(), &mut out)
        };
        if ok != 0 && !out.is_null() {
            Some(out)
        } else {
            None
        }
    }

    fn dict_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
        let v = dict_get(dict, key)?;
        if unsafe { CFGetTypeID(v) != CFNumberGetTypeID() } {
            return None;
        }
        let n = unsafe { CFNumber::wrap_under_get_rule(v as _) };
        n.to_i64()
    }

    fn dict_f64(dict: CFDictionaryRef, key: &str) -> Option<f64> {
        let v = dict_get(dict, key)?;
        if unsafe { CFGetTypeID(v) != CFNumberGetTypeID() } {
            return None;
        }
        let n = unsafe { CFNumber::wrap_under_get_rule(v as _) };
        n.to_f64()
    }

    fn dict_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
        let v = dict_get(dict, key)?;
        if unsafe { CFGetTypeID(v) != CFStringGetTypeID() } {
            return None;
        }
        let s = unsafe { CFString::wrap_under_get_rule(v as _) };
        Some(s.to_string())
    }

    fn dict_bounds(dict: CFDictionaryRef) -> Option<Rect> {
        let v = dict_get(dict, "kCGWindowBounds")?;
        let mut rect = CGRect::default();
        let ok = unsafe { CGRectMakeWithDictionaryRepresentation(v as CFDictionaryRef, &mut rect) };
        if !ok || rect.size.width <= 0.0 || rect.size.height <= 0.0 {
            return None;
        }
        Some(Rect {
            x: rect.origin.x,
            y: rect.origin.y,
            width: rect.size.width,
            height: rect.size.height,
        })
    }

    pub fn list_visible_windows() -> Vec<VisibleWindow> {
        const K_ON_SCREEN_ONLY: u32 = 1 << 0;
        const K_EXCLUDE_DESKTOP: u32 = 1 << 4;
        const K_NULL_WINDOW_ID: u32 = 0;
        let self_pid = std::process::id();
        let raw = unsafe {
            CGWindowListCopyWindowInfo(K_ON_SCREEN_ONLY | K_EXCLUDE_DESKTOP, K_NULL_WINDOW_ID)
        };
        if raw.is_null() {
            return Vec::new();
        }
        if unsafe { CFGetTypeID(raw.cast()) != CFArrayGetTypeID() } {
            unsafe { CFRelease(raw.cast()) };
            return Vec::new();
        }
        let arr = raw as CFArrayRef;
        let count = unsafe { CFArrayGetCount(arr) };
        let mut out = Vec::with_capacity(count.max(0) as usize);
        for i in 0..count {
            let item = unsafe { CFArrayGetValueAtIndex(arr, i) } as CFDictionaryRef;
            if item.is_null() {
                continue;
            }
            let alpha = dict_f64(item, "kCGWindowAlpha").unwrap_or(0.0);
            if alpha <= 0.01 {
                continue;
            }
            let pid = dict_i64(item, "kCGWindowOwnerPID").unwrap_or(0).max(0) as u32;
            if pid == 0 || pid == self_pid {
                continue;
            }
            let Some(bounds) = dict_bounds(item) else {
                continue;
            };
            let id = dict_i64(item, "kCGWindowNumber").unwrap_or(0).max(0) as u32;
            let layer = dict_i64(item, "kCGWindowLayer").unwrap_or(0) as i32;
            let owner = dict_string(item, "kCGWindowOwnerName").unwrap_or_default();
            out.push(VisibleWindow {
                id,
                pid,
                owner,
                layer,
                bounds,
            });
        }
        unsafe { CFRelease(raw.cast()) };
        out
    }

    pub fn finder_pid() -> Option<u32> {
        const K_ON_SCREEN_ONLY: u32 = 1 << 0;
        const K_NULL_WINDOW_ID: u32 = 0;
        let self_pid = std::process::id();
        let raw = unsafe { CGWindowListCopyWindowInfo(K_ON_SCREEN_ONLY, K_NULL_WINDOW_ID) };
        if raw.is_null() {
            return None;
        }
        if unsafe { CFGetTypeID(raw.cast()) != CFArrayGetTypeID() } {
            unsafe { CFRelease(raw.cast()) };
            return None;
        }
        let arr = raw as CFArrayRef;
        let count = unsafe { CFArrayGetCount(arr) };
        let mut found = None;
        for i in 0..count {
            let item = unsafe { CFArrayGetValueAtIndex(arr, i) } as CFDictionaryRef;
            if item.is_null() {
                continue;
            }
            let pid = dict_i64(item, "kCGWindowOwnerPID").unwrap_or(0).max(0) as u32;
            if pid == 0 || pid == self_pid {
                continue;
            }
            if let Some(owner) = dict_string(item, "kCGWindowOwnerName") {
                if owner.eq_ignore_ascii_case("Finder") {
                    found = Some(pid);
                    break;
                }
            }
        }
        unsafe { CFRelease(raw.cast()) };
        found
    }

    pub fn frontmost_pid() -> Option<u32> {
        autoreleasepool(|_| unsafe {
            let cls = AnyClass::get(c"NSWorkspace")?;
            let ws: *mut AnyObject = objc2::msg_send![cls, sharedWorkspace];
            if ws.is_null() {
                return None;
            }
            let app: *mut AnyObject = objc2::msg_send![ws, frontmostApplication];
            if app.is_null() {
                return None;
            }
            let pid: i32 = objc2::msg_send![app, processIdentifier];
            if pid > 0 {
                Some(pid as u32)
            } else {
                None
            }
        })
    }

    pub fn activate_pid(pid: u32) {
        autoreleasepool(|_| unsafe {
            let Some(cls) = AnyClass::get(c"NSRunningApplication") else {
                return;
            };
            let app: *mut AnyObject = objc2::msg_send![
                cls,
                runningApplicationWithProcessIdentifier: pid as i32
            ];
            if app.is_null() {
                return;
            }
            // NSApplicationActivateIgnoringOtherApps = 1 << 1
            let opts: usize = 1 << 1;
            let _: Bool = objc2::msg_send![app, activateWithOptions: opts];
        });
    }

    pub fn post_f11_tagged() {
        let Ok(src) = CGEventSource::new(CGEventSourceStateID::Private) else {
            return;
        };
        if let Ok(down) = CGEvent::new_keyboard_event(src.clone(), 103, true) {
            down.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, AGENT_EVENT_TAG);
            down.post(CGEventTapLocation::HID);
        }
        std::thread::sleep(std::time::Duration::from_millis(12));
        if let Ok(up) = CGEvent::new_keyboard_event(src, 103, false) {
            up.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, AGENT_EVENT_TAG);
            up.post(CGEventTapLocation::HID);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    fn win(id: u32, owner: &str, layer: i32, bounds: Rect) -> VisibleWindow {
        VisibleWindow {
            id,
            pid: id + 100,
            owner: owner.into(),
            layer,
            bounds,
        }
    }

    #[test]
    fn wallpaper_hit_test_ignores_compositor_and_loginwindow_shields() {
        let disp = rect(0.0, 0.0, 1440.0, 900.0);
        let windows = vec![
            win(1, "Window Server", 2147483646, disp),
            win(2, "loginwindow", 2001, rect(-15000.0, -15000.0, 30000.0, 30000.0)),
            win(3, "Window Server", 24, rect(0.0, 0.0, 1440.0, 28.0)),
            win(4, "Dock", 20, disp), // full-screen dimmer
            win(5, "Dock", 20, rect(400.0, 840.0, 640.0, 60.0)), // actual Dock bar
            win(6, "Safari", 0, rect(100.0, 100.0, 600.0, 500.0)),
        ];
        // Bare wallpaper
        assert!(!is_interactive_window_at(Point { x: 1000.0, y: 500.0 }, &windows, Some(disp)));
        // Inside Safari
        assert!(is_interactive_window_at(Point { x: 300.0, y: 300.0 }, &windows, Some(disp)));
        // Menu bar
        assert!(is_interactive_window_at(Point { x: 50.0, y: 12.0 }, &windows, Some(disp)));
        // Dock bar
        assert!(is_interactive_window_at(Point { x: 700.0, y: 870.0 }, &windows, Some(disp)));
    }

    #[test]
    fn detects_show_desktop_when_windows_disappear_from_interior() {
        let disp = rect(0.0, 0.0, 1440.0, 900.0);
        let before = snapshot_from_windows(
            disp,
            Some(101),
            &[
                win(1, "Safari", 0, rect(100.0, 100.0, 800.0, 600.0)),
                win(2, "Terminal", 0, rect(500.0, 200.0, 600.0, 500.0)),
            ],
        );
        let after_pushed = snapshot_from_windows(
            disp,
            Some(101),
            &[
                win(1, "Safari", 0, rect(1430.0, 100.0, 800.0, 600.0)),
                win(2, "Terminal", 0, rect(1435.0, 200.0, 600.0, 500.0)),
            ],
        );
        let after_normal = snapshot_from_windows(
            disp,
            Some(101),
            &[win(1, "Safari", 0, rect(100.0, 100.0, 800.0, 600.0))],
        );
        assert!(did_trigger_show_desktop(&before, &after_pushed));
        assert!(!did_trigger_show_desktop(&before, &after_normal));
    }

    #[test]
    fn maps_apps_across_dual_displays_and_locates_aliases() {
        let displays = vec![
            (1, rect(0.0, 0.0, 1440.0, 900.0)),
            (2, rect(1440.0, 0.0, 1920.0, 1080.0)),
        ];
        let windows = vec![
            win(1, "Safari", 0, rect(100.0, 100.0, 900.0, 700.0)),
            win(2, "Discord", 0, rect(1600.0, 100.0, 1200.0, 800.0)),
            win(3, "Code", 0, rect(1500.0, 150.0, 1000.0, 700.0)),
            win(4, "Window Server", 24, rect(0.0, 0.0, 1440.0, 28.0)),
        ];
        let map = apps_by_display(&displays, &windows);
        assert_eq!(map[&1], vec!["Safari"]);
        assert_eq!(map[&2], vec!["Discord", "Code"]);
        assert_eq!(find_app_display_id("discord", &displays, &windows), Some(2));
        assert_eq!(find_app_display_id("Visual Studio Code", &displays, &windows), Some(2));
        assert_eq!(find_app_display_id("Slack", &displays, &windows), None);
    }
}
