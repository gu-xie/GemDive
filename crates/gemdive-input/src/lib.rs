mod ax;
mod desktop;
mod driver;
mod monitor;
mod permissions;

pub use ax::{
    choose_snap_target, collect_visible_controls, extract_target_label, matches_expected,
    probe_element_at, snap_point_to_control, AxControl, AxIdentity, AX_PROBE_TIMEOUT_MS,
};
pub use desktop::{
    apps_for_display_rects, capture_desktop_snapshot, did_trigger_show_desktop,
    is_click_wallpaper_to_show_desktop_enabled, is_wallpaper_click, locate_app_display,
    recover_from_show_desktop, DesktopSnapshot, VisibleWindow,
};
pub use driver::{current_cursor_location, InputDriver, InputError, AGENT_EVENT_TAG};
pub use monitor::{MonitorEvent, TakeoverMonitor, PHYSICAL_MOVE_THRESHOLD_PX};
pub use permissions::{
    check_permissions, is_accessibility_trusted, is_screen_recording_granted,
    is_secure_event_input_enabled, request_accessibility_prompt, request_microphone_access,
    request_screen_recording,
};
