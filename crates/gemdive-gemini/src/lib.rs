//! Gemini model clients:
//! - Live Interactions WebSocket (`Duplex 1` + `Live 1`, `store: false`)
//! - Decisions API (`Gemini Decision 2`, `POST /v1beta/decisions`) — Milestone 3
//! - Computer Use (`Gemini 4 Hydrogen`, Interactions API) — Milestone 4

pub mod decision;
pub mod hydrogen;
pub mod live;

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
#[serde(rename_all = "kebab-case")]
pub enum ModelRole {
    LiveDuplex1,
    Live1,
    Decision2,
    Hydrogen4,
}

/// Cumulative usage delta recorded by interaction or request ID.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDelta {
    pub duplex_seconds: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}
