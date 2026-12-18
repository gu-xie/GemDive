use gemdive_core::PermissionsState;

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

#[cfg(target_os = "macos")]
mod macos {
    use core_foundation::base::TCFType;
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::string::CFString;
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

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

    pub fn is_microphone_authorized() -> bool {
        let Some(cls) = AnyClass::get(c"AVCaptureDevice") else {
            return false;
        };
        // AVMediaTypeAudio is the four-char NSString/CFString constant "soun".
        let media = CFString::new("soun");
        let media_ptr = media.as_CFTypeRef() as *const AnyObject;
        // AVAuthorizationStatusAuthorized == 3.
        let status: isize = unsafe { msg_send![cls, authorizationStatusForMediaType: media_ptr] };
        status == 3
    }

    pub fn request_accessibility_prompt() -> bool {
        let key = CFString::new("AXTrustedCheckOptionPrompt");
        let val = CFBoolean::true_value();
        let dict = CFDictionary::from_CFType_pairs(&[(key, val)]);
        unsafe { AXIsProcessTrustedWithOptions(dict.as_concrete_TypeRef()) }
    }
}
