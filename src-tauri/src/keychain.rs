//! macOS Keychain storage for the Gemini API key with `GEMINI_API_KEY` env fallback.
//! Uses `security-framework` directly so secrets never appear in process arguments
//! or logs.

use serde::Serialize;

#[cfg(target_os = "macos")]
const SERVICE: &str = "com.guxie.gemdive";
#[cfg(target_os = "macos")]
const ACCOUNT: &str = "gemini-api-key";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeyStatus {
    pub configured: bool,
    /// `"env"` when loaded from `GEMINI_API_KEY`, `"keychain"` when stored in macOS Keychain.
    pub source: Option<&'static str>,
    /// Safe masked preview (e.g. `AIza••••9xQ2`) — never the full key.
    pub masked_hint: Option<String>,
}

fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() < 10 {
        return "••••••••".into();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

fn load_with_source() -> Option<(String, &'static str)> {
    if let Ok(env_key) = std::env::var("GEMINI_API_KEY") {
        let trimmed = env_key.trim();
        if !trimmed.is_empty() {
            return Some((trimmed.to_string(), "env"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(bytes) = security_framework::passwords::get_generic_password(SERVICE, ACCOUNT) {
            if let Ok(s) = String::from_utf8(bytes) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some((trimmed.to_string(), "keychain"));
                }
            }
        }
    }
    None
}

pub fn load_api_key() -> Option<String> {
    load_with_source().map(|(k, _)| k)
}

pub fn has_api_key() -> bool {
    load_with_source().is_some()
}

pub fn api_key_status() -> ApiKeyStatus {
    match load_with_source() {
        Some((key, source)) => ApiKeyStatus {
            configured: true,
            source: Some(source),
            masked_hint: Some(mask_key(&key)),
        },
        None => ApiKeyStatus {
            configured: false,
            source: None,
            masked_hint: None,
        },
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_api_keys_safely() {
        assert_eq!(mask_key("AIzaSyD1234567890abcd"), "AIza••••abcd");
        assert_eq!(mask_key("short"), "••••••••");
    }
}
