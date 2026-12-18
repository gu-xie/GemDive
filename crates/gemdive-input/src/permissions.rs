use gemdive_core::PermissionsState;

/// Fast single-permission check for Accessibility (avoids querying Screen
/// Recording and Microphone TCC IPC on every mouse/key dispatch).
pub fn is_accessibility_trusted() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::is_accessibility_trusted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Fast single-permission check for Screen Recording without querying mic TCC.
pub fn is_screen_recording_granted() -> bool {
    #[cfg(target_os = "macos")]
    {
        core_graphics::access::ScreenCaptureAccess.preflight()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Checks macOS Accessibility, Screen Recording, and Microphone permissions
/// without displaying a prompt.
pub fn check_permissions() -> PermissionsState {
    #[cfg(target_os = "macos")]
    {
        PermissionsState {
            accessibility: macos::is_accessibility_trusted(),
            screen_recording: core_graphics::access::ScreenCaptureAccess.preflight(),
            microphone: macos::is_microphone_authorized(),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        PermissionsState::default()
    }
}

/// Returns `true` when macOS Secure Event Input is active (e.g. focused password
/// field or sign-in prompt). Callers should pause screen capture and typing.
pub fn is_secure_event_input_enabled() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::is_secure_input()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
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

/// Requests macOS Microphone access if currently undetermined. Returns `true`
/// if already authorized, `false` if prompted or previously denied.
pub fn request_microphone_access() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::request_microphone_access()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use block2::RcBlock;
    use core_foundation::base::TCFType;
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::string::CFString;
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, Bool};

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    }

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn IsSecureEventInputEnabled() -> bool;
    }

    #[link(name = "AVFoundation", kind = "framework")]
    extern "C" {}

    pub fn is_accessibility_trusted() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    pub fn is_secure_input() -> bool {
        unsafe { IsSecureEventInputEnabled() }
    }

    fn mic_status() -> isize {
        let Some(cls) = AnyClass::get(c"AVCaptureDevice") else {
            return -1;
        };
        let media = CFString::new("soun");
        let media_ptr = media.as_CFTypeRef() as *const AnyObject;
        unsafe { msg_send![cls, authorizationStatusForMediaType: media_ptr] }
    }

    pub fn is_microphone_authorized() -> bool {
        mic_status() == 3
    }

    pub fn request_microphone_access() -> bool {
        let status = mic_status();
        if status == 3 {
            return true;
        }
        if status == 0 {
            if let Some(cls) = AnyClass::get(c"AVCaptureDevice") {
                let media = CFString::new("soun");
                let media_ptr = media.as_CFTypeRef() as *const AnyObject;
                let block = RcBlock::new(|_granted: Bool| {});
                let _: () = unsafe {
                    msg_send![cls, requestAccessForMediaType: media_ptr, completionHandler: &*block]
                };
            }
        }
        false
    }

    pub fn request_accessibility_prompt() -> bool {
        let key = CFString::new("AXTrustedCheckOptionPrompt");
        let val = CFBoolean::true_value();
        let dict = CFDictionary::from_CFType_pairs(&[(key, val)]);
        unsafe { AXIsProcessTrustedWithOptions(dict.as_concrete_TypeRef()) }
    }
}
