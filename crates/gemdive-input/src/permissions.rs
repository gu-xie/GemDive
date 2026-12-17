use gemdive_core::PermissionsState;

/// Checks macOS Accessibility and Screen Recording permissions without prompting.
/// Microphone permission wiring lands with `gemdive-audio` in Milestone 2.
pub fn check_permissions() -> PermissionsState {
    #[cfg(target_os = "macos")]
    {
        PermissionsState {
            accessibility: macos::is_accessibility_trusted(),
            screen_recording: core_graphics::access::ScreenCaptureAccess.preflight(),
            microphone: false,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        PermissionsState::default()
    }
}

/// Prompts the macOS Accessibility permission dialog if not yet trusted.
pub fn request_accessibility_prompt() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::request_accessibility_prompt()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Prompts the macOS Screen Recording permission dialog if not yet granted.
pub fn request_screen_recording() -> bool {
    #[cfg(target_os = "macos")]
    {
        core_graphics::access::ScreenCaptureAccess.request()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use core_foundation::base::TCFType;
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::string::CFString;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    }

    pub fn is_accessibility_trusted() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    pub fn request_accessibility_prompt() -> bool {
        let key = CFString::new("AXTrustedCheckOptionPrompt");
        let val = CFBoolean::true_value();
        let dict = CFDictionary::from_CFType_pairs(&[(key, val)]);
        unsafe { AXIsProcessTrustedWithOptions(dict.as_concrete_TypeRef()) }
    }
}
