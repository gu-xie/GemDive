//! macOS Keychain storage for the Gemini API key with `GEMINI_API_KEY` env fallback.
//! Uses `security-framework` directly so secrets never appear in process arguments
//! or logs.

#[cfg(target_os = "macos")]
const SERVICE: &str = "com.guxie.gemdive";
#[cfg(target_os = "macos")]
const ACCOUNT: &str = "gemini-api-key";

pub fn load_api_key() -> Option<String> {
    if let Ok(env_key) = std::env::var("GEMINI_API_KEY") {
        let trimmed = env_key.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(bytes) = security_framework::passwords::get_generic_password(SERVICE, ACCOUNT) {
            if let Ok(s) = String::from_utf8(bytes) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

pub fn has_api_key() -> bool {
    load_api_key().is_some()
}

pub fn save_api_key(key: &str) -> Result<(), String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err("API key cannot be empty".into());
    }
    #[cfg(target_os = "macos")]
    {
        security_framework::passwords::set_generic_password(SERVICE, ACCOUNT, trimmed.as_bytes())
            .map_err(|_| "Failed to save API key to macOS Keychain".to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("Keychain storage is macOS-only; set GEMINI_API_KEY instead".into())
    }
}

pub fn delete_api_key() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let _ = security_framework::passwords::delete_generic_password(SERVICE, ACCOUNT);
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(())
    }
}
