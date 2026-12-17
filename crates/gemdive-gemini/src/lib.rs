//! Gemini model clients:
//! - Live Interactions WebSocket (`Duplex 1` + `Live 1`, `store: false`) — Milestone 2
//! - Decisions API (`Gemini Decision 2`, `POST /v1beta/decisions`) — Milestone 3
//! - Computer Use (`Gemini 4 Hydrogen`, Interactions API) — Milestone 4

use serde::{Deserialize, Serialize};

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
