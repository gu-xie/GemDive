//! Native macOS drag-and-drop helper for dragging `GemDive.app` directly into
//! System Settings → Privacy & Security (Accessibility / Screen Recording), plus
//! a "Reveal in Finder" fallback.

use std::path::PathBuf;

/// Resolves the running `.app` bundle directory on macOS, falling back to the
/// current executable path during unpackaged `cargo run` development.
pub fn app_bundle_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    for ancestor in exe.ancestors() {
        if ancestor.extension().and_then(|s| s.to_str()) == Some("app") && ancestor.is_dir() {
            return Ok(ancestor.to_path_buf());
        }
    }
    Ok(exe)
}

/// Reveals `GemDive.app` (or the dev binary) in Finder.
pub fn reveal_in_finder() -> Result<(), String> {
    let path = app_bundle_path()?;
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg("-R")
            .arg(&path)
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Err("Reveal in Finder is only supported on macOS".into())
    }
}

/// Starts a native `NSDraggingSession` carrying the file URL for `GemDive.app`.
pub fn start_app_drag(window: &tauri::WebviewWindow) -> Result<(), String> {
    let path = app_bundle_path()?;
    #[cfg(target_os = "macos")]
    {
        let win = window.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        window
            .run_on_main_thread(move || {
                let res = macos::begin_file_drag(&win, &path);
                let _ = tx.send(res);
            })
            .map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, path);
        Err("Native app dragging is only supported on macOS".into())
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::path::Path;
    use std::ptr;
    use std::sync::OnceLock;

    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyClass, AnyObject, NSObject};
    use objc2::{define_class, msg_send, ClassType};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "GemDiveDragSource"]
        struct GemDiveDragSource;

        impl GemDiveDragSource {
            #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
            fn source_operation_mask(
                &self,
                _session: *const AnyObject,
                _context: isize,
            ) -> usize {
                // NSDragOperationCopy (1) | NSDragOperationLink (2) | NSDragOperationGeneric (4)
                7
            }
        }
    );

    struct SendSourcePtr(*const AnyObject);
    unsafe impl Send for SendSourcePtr {}
    unsafe impl Sync for SendSourcePtr {}

    static DRAG_SOURCE: OnceLock<SendSourcePtr> = OnceLock::new();

    fn drag_source() -> *const AnyObject {
        DRAG_SOURCE
            .get_or_init(|| unsafe {
                let obj: Retained<GemDiveDragSource> = msg_send![GemDiveDragSource::class(), new];
                let raw = Retained::into_raw(obj) as *const AnyObject;
                SendSourcePtr(raw)
            })
            .0
    }

    pub fn begin_file_drag(window: &tauri::WebviewWindow, path: &Path) -> Result<(), String> {
        let path_str = path
            .to_str()
            .ok_or_else(|| "App path contains invalid UTF-8".to_string())?;
        let ns_window = window.ns_window().map_err(|e| e.to_string())? as *mut AnyObject;
        if ns_window.is_null() {
            return Err("Window handle unavailable".into());
        }

        autoreleasepool(|_| unsafe {
            let content_view: *mut AnyObject = msg_send![ns_window, contentView];
            if content_view.is_null() {
                return Err("Window contentView unavailable".into());
            }

            let Some(app_cls) = AnyClass::get(c"NSApplication") else {
                return Err("NSApplication class unavailable".into());
            };
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            let event: *mut AnyObject = msg_send![app, currentEvent];
            if event.is_null() {
                return Err("No active pointer event for drag".into());
            }

            let cf_path = CFString::new(path_str);
            let ns_path = cf_path.as_CFTypeRef() as *const AnyObject;

            let Some(url_cls) = AnyClass::get(c"NSURL") else {
                return Err("NSURL class unavailable".into());
            };
            let is_dir = path.is_dir();
            let file_url: *mut AnyObject =
                msg_send![url_cls, fileURLWithPath: ns_path, isDirectory: is_dir];
            if file_url.is_null() {
                return Err("Failed to create file URL for app bundle".into());
            }

            let Some(item_cls) = AnyClass::get(c"NSDraggingItem") else {
                return Err("NSDraggingItem class unavailable".into());
            };
            let item_alloc: *mut AnyObject = msg_send![item_cls, alloc];
            let item: *mut AnyObject =
                msg_send![item_alloc, initWithPasteboardWriter: file_url];
            if item.is_null() {
                return Err("Failed to initialize NSDraggingItem".into());
            }
            let item: Retained<AnyObject> =
                Retained::from_raw(item).ok_or_else(|| "Null NSDraggingItem".to_string())?;

            let Some(ws_cls) = AnyClass::get(c"NSWorkspace") else {
                return Err("NSWorkspace class unavailable".into());
            };
            let ws: *mut AnyObject = msg_send![ws_cls, sharedWorkspace];
            let icon: *mut AnyObject = msg_send![ws, iconForFile: ns_path];
            if !icon.is_null() {
                let _: () = msg_send![icon, setSize: CGSize::new(56.0, 56.0)];
            }

            let win_loc: CGPoint = msg_send![event, locationInWindow];
            let view_loc: CGPoint =
                msg_send![content_view, convertPoint: win_loc, fromView: ptr::null::<AnyObject>()];
            let frame = CGRect::new(
                CGPoint::new(view_loc.x - 28.0, view_loc.y - 28.0),
                CGSize::new(56.0, 56.0),
            );
            let _: () = msg_send![&*item, setDraggingFrame: frame, contents: icon];

            let Some(arr_cls) = AnyClass::get(c"NSArray") else {
                return Err("NSArray class unavailable".into());
            };
            let items: *mut AnyObject = msg_send![arr_cls, arrayWithObject: &*item];
            let source = drag_source();
            let _session: *mut AnyObject = msg_send![
                content_view,
                beginDraggingSessionWithItems: items,
                event: event,
                source: source
            ];
            Ok(())
        })
    }
}
