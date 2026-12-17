use std::sync::mpsc;
use std::time::Duration;

use gemdive_core::Point;
use serde::{Deserialize, Serialize};

/// Opensky-derived macOS Accessibility probe timeout so slow/hung apps never
/// stall the actuation or stop paths.
pub const AX_PROBE_TIMEOUT_MS: u64 = 310;

/// Lightweight Accessibility identity returned by `probe_element_at`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AxIdentity {
    pub role: Option<String>,
    pub title: Option<String>,
}

/// Queries the macOS Accessibility element at global display point `pt` on a
/// detached worker thread, returning `None` on timeout or unavailable element.
pub fn probe_element_at(pt: Point) -> Option<AxIdentity> {
    if !crate::check_permissions().accessibility {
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
        rx.recv_timeout(Duration::from_millis(AX_PROBE_TIMEOUT_MS))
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
    use std::ffi::c_void;
    use std::ptr;

    use core_foundation::base::{CFRelease, CFTypeRef, TCFType};
    use core_foundation::string::CFString;
    use gemdive_core::Point;

    use super::AxIdentity;

    type AXUIElementRef = *mut c_void;
    type AXError = i32;
    const K_AX_ERROR_SUCCESS: AXError = 0;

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
    }

    fn copy_string_attr(el: AXUIElementRef, name: &str) -> Option<String> {
        let attr = CFString::new(name);
        let mut out: CFTypeRef = ptr::null();
        let err = unsafe { AXUIElementCopyAttributeValue(el, attr.as_CFTypeRef(), &mut out) };
        if err != K_AX_ERROR_SUCCESS || out.is_null() {
            return None;
        }
        // Only treat CFString values as strings.
        let type_id = unsafe { core_foundation::base::CFGetTypeID(out) };
        if type_id != CFString::type_id() {
            unsafe { CFRelease(out) };
            return None;
        }
        let s = unsafe { CFString::wrap_under_create_rule(out as _) };
        Some(s.to_string())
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
