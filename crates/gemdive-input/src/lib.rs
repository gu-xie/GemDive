mod ax;
mod driver;
mod monitor;
mod permissions;

pub use ax::{
    collect_visible_controls, matches_expected, probe_element_at, AxControl, AxIdentity,
    AX_PROBE_TIMEOUT_MS,
};
pub use driver::{current_cursor_location, InputDriver, InputError, AGENT_EVENT_TAG};
pub use monitor::{MonitorEvent, TakeoverMonitor, PHYSICAL_MOVE_THRESHOLD_PX};
pub use permissions::{
    check_permissions, is_accessibility_trusted, is_screen_recording_granted,
    is_secure_event_input_enabled, request_accessibility_prompt, request_microphone_access,
    request_screen_recording,
};
