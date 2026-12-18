//! Gemini model clients:
//! - Live Interactions WebSocket (`Duplex 1` + `Live 1`, `store: false`)
//! - Decisions API (`Gemini Decision 2`, `POST /v1beta/decisions`) — Milestone 3
//! - Computer Use (`Gemini 4 Hydrogen`, Interactions API) — Milestone 4

pub mod decision;
pub mod hydrogen;
pub mod live;
pub mod planner;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MODEL_DUPLEX_1: &str = "gemini-live-duplex-1";
pub const MODEL_LIVE_1: &str = "gemini-live-1";
pub const MODEL_DECISION_2: &str = "gemini-decision-2";
pub const MODEL_HYDROGEN_4: &str = "gemini-4-hydrogen";

#[derive(Debug, Error)]
pub enum GeminiError {
    #[error("missing GEMINI_API_KEY")]
    MissingApiKey,
    #[error("API key was rejected by Google AI ({0})")]
    InvalidApiKey(String),
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("WebSocket error: {0}")]
    WebSocket(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("Duplex 1 does not accept mid-session typed turns; hand off to Live 1")]
    TypedTurnUnsupportedInDuplex,
    #[error("session channel closed")]
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelRole {
    #[serde(rename = "live-duplex-1", alias = "live-duplex1")]
    LiveDuplex1,
    #[serde(rename = "live-1", alias = "live1")]
    Live1,
    #[serde(rename = "decision-2", alias = "decision2")]
    Decision2,
    #[serde(rename = "hydrogen-4", alias = "hydrogen4")]
    Hydrogen4,
}

/// Extracts a concise, human-readable message from a Gemini REST error body.
pub fn extract_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(msg) = v
            .pointer("/error/message")
            .or_else(|| v.get("message"))
            .and_then(serde_json::Value::as_str)
        {
            return msg.trim().to_string();
        }
    }
    let trimmed = body.trim();
    if trimmed.len() > 200 {
        format!("{}…", &trimmed[..200])
    } else {
        trimmed.to_string()
    }
}

/// Cumulative usage delta recorded by interaction or request ID.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDelta {
    pub duplex_seconds: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

const MODELS_CHECK_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models?pageSize=5";

fn classify_verify_status(status: u16, body: &str) -> Result<(), GeminiError> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    if matches!(status, 400 | 401 | 403) {
        let detail = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(serde_json::Value::as_str)
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(GeminiError::InvalidApiKey(detail));
    }
    Err(GeminiError::Http(format!("HTTP {status}")))
}

/// Performs a lightweight, zero-token-cost `GET /v1beta/models?pageSize=5`
/// check to confirm `api_key` is accepted by Google AI.
pub async fn verify_api_key(api_key: &str) -> Result<usize, GeminiError> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return Err(GeminiError::MissingApiKey);
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|e| GeminiError::Http(e.to_string()))?;
    let resp = client
        .get(MODELS_CHECK_URL)
        .header("x-goog-api-key", trimmed)
        .send()
        .await
        .map_err(|e| GeminiError::Http(e.to_string()))?;
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    classify_verify_status(status, &body)?;
    let count = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("models")?.as_array().map(Vec::len))
        .unwrap_or(0);
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_api_key_verify_responses() {
        assert!(classify_verify_status(200, r#"{"models":[]}"#).is_ok());
        assert!(matches!(
            classify_verify_status(400, r#"{"error":{"message":"API key not valid."}}"#),
            Err(GeminiError::InvalidApiKey(ref m)) if m.contains("not valid")
        ));
        assert!(matches!(
            classify_verify_status(403, ""),
            Err(GeminiError::InvalidApiKey(_))
        ));
        assert!(matches!(
            classify_verify_status(503, ""),
            Err(GeminiError::Http(_))
        ));
    }
}
