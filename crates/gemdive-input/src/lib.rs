mod driver;
mod monitor;
mod permissions;

pub use driver::{InputDriver, InputError, AGENT_EVENT_TAG};
pub use monitor::{MonitorEvent, TakeoverMonitor, PHYSICAL_MOVE_THRESHOLD_PX};
pub use permissions::{
    check_permissions, request_accessibility_prompt, request_screen_recording,
};
