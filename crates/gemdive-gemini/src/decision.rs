use std::collections::HashMap;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{GeminiError, UsageDelta, MODEL_DECISION_2};

pub const DECISIONS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/decisions";

/// Default minimum probability margin between top-1 and top-2 options before
/// accepting a Decision 2 target match (otherwise return `Uncertain`).
pub const DEFAULT_MIN_MARGIN: f64 = 0.25;
pub const DEFAULT_MIN_CONFIDENCE: f64 = 0.65;
pub const DEFAULT_BLOCKED_THRESHOLD: f64 = 0.5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateControl {
    pub id: String,
    pub label: String,
    pub context: String,
}

/// Rust-owned candidate set; coordinates stay local in Rust and are never sent
/// to Decision 2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateSet {
    pub task: String,
    pub revision: u64,
    pub epoch: u64,
    pub frame_id: String,
    pub controls: Vec<CandidateControl>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionResult {
    pub frame_id: String,
    pub epoch: u64,
    pub revision: u64,
    pub choice: Option<String>,
    pub scores: HashMap<String, f64>,
    pub blocked_probability: f64,
    pub confidence: f64,
    pub usage: UsageDelta,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Selected(String),
    Blocked,
    Uncertain,
}

impl DecisionResult {
    /// Applies winner-margin and blocked-view thresholds. Always fails closed.
    pub fn evaluate(&self, min_confidence: f64, min_margin: f64, blocked_threshold: f64) -> Verdict {
        if self.blocked_probability >= blocked_threshold || self.confidence < min_confidence {
            return if self.blocked_probability >= blocked_threshold {
                Verdict::Blocked
            } else {
                Verdict::Uncertain
            };
        }
        let Some(winner) = self.choice.as_deref() else {
            return Verdict::Uncertain;
        };
        if matches!(winner, "none" | "ambiguous") {
            return Verdict::Uncertain;
        }
        let mut sorted: Vec<(&str, f64)> = self
            .scores
            .iter()
            .map(|(k, v)| (k.as_str(), *v))
            .collect();
        sorted.sort_by(|a, b| b.1.total_cmp(&a.1));
        if let Some((top_id, top_score)) = sorted.first() {
            if *top_id != winner {
                return Verdict::Uncertain;
            }
            let second = sorted.get(1).map_or(0.0, |(_, s)| *s);
            if top_score - second < min_margin {
                return Verdict::Uncertain;
            }
        }
        Verdict::Selected(winner.to_string())
    }
}

pub fn build_decision_payload(set: &CandidateSet, marked_jpeg: &[u8]) -> Value {
    let mut options: Vec<String> = set.controls.iter().map(|c| c.id.clone()).collect();
    options.push("none".into());
    options.push("ambiguous".into());

    let catalog = set
        .controls
        .iter()
        .map(|c| format!("[{}] {} ({})", c.id, c.label, c.context))
        .collect::<Vec<_>>()
        .join("\n");

    json!({
        "model": MODEL_DECISION_2,
        "input": [
            {
                "type": "image",
                "mime_type": "image/jpeg",
                "data": B64.encode(marked_jpeg),
            },
            {
                "type": "text",
                "text": format!("Goal: {}\nNumbered controls:\n{}", set.task, catalog),
            }
        ],
        "questions": {
            "target": {
                "type": "choice",
                "instructions": "Select the control ID matching the user's goal, or 'none' if absent, or 'ambiguous' if multiple fit.",
                "options": options,
            },
            "is_blocked": {
                "type": "noul",
                "instructions": "Is the target obscured by a modal dialog, permission prompt, or sign-in screen?",
            }
        }
    })
}

pub fn parse_decision_response(set: &CandidateSet, body: &Value) -> Result<DecisionResult, GeminiError> {
    let target = body
        .pointer("/answers/target")
        .ok_or_else(|| GeminiError::Protocol("missing answers.target".into()))?;
    let blocked = body
        .pointer("/answers/is_blocked/noul")
        .and_then(Value::as_f64)
        .unwrap_or(1.0); // fail closed
    let choice = target
        .get("choice")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let confidence = target
        .get("confidence")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let mut scores = HashMap::new();
    if let Some(obj) = target
        .get("probabilities")
        .or_else(|| target.get("scores"))
        .and_then(Value::as_object)
    {
        for (k, v) in obj {
            if let Some(f) = v.as_f64() {
                scores.insert(k.clone(), f);
            }
        }
    }
    let usage = UsageDelta {
        duplex_seconds: 0,
        input_tokens: body
            .pointer("/usage/input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        output_tokens: 0,
    };
    Ok(DecisionResult {
        frame_id: set.frame_id.clone(),
        epoch: set.epoch,
        revision: set.revision,
        choice,
        scores,
        blocked_probability: blocked,
        confidence,
        usage,
    })
}

/// Calls `POST /v1beta/decisions` with a strict timeout. Fails closed on error.
pub async fn rank_candidates(
    api_key: &str,
    set: &CandidateSet,
    marked_jpeg: &[u8],
) -> Result<DecisionResult, GeminiError> {
    if api_key.trim().is_empty() {
        return Err(GeminiError::MissingApiKey);
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(1_500))
        .build()
        .map_err(|e| GeminiError::Http(e.to_string()))?;
    let resp = client
        .post(DECISIONS_URL)
        .header("x-goog-api-key", api_key)
        .json(&build_decision_payload(set, marked_jpeg))
        .send()
        .await
        .map_err(|e| GeminiError::Http(e.to_string()))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(GeminiError::Http(format!("{status}: {text}")));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| GeminiError::Protocol(e.to_string()))?;
    parse_decision_response(set, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_set() -> CandidateSet {
        CandidateSet {
            task: "Show overdue invoices".into(),
            revision: 1,
            epoch: 3,
            frame_id: "f-9".into(),
            controls: vec![
                CandidateControl {
                    id: "1".into(),
                    label: "All".into(),
                    context: "filter".into(),
                },
                CandidateControl {
                    id: "2".into(),
                    label: "Overdue".into(),
                    context: "filter".into(),
                },
            ],
        }
    }

    #[test]
    fn evaluates_margin_and_blocked_fail_closed() {
        let set = sample_set();
        let clear = parse_decision_response(
            &set,
            &json!({
                "answers": {
                    "target": { "choice": "2", "confidence": 0.92, "probabilities": { "1": 0.05, "2": 0.90 } },
                    "is_blocked": { "noul": 0.02 }
                }
            }),
        )
        .unwrap();
        assert_eq!(
            clear.evaluate(DEFAULT_MIN_CONFIDENCE, DEFAULT_MIN_MARGIN, DEFAULT_BLOCKED_THRESHOLD),
            Verdict::Selected("2".into())
        );

        let narrow = parse_decision_response(
            &set,
            &json!({
                "answers": {
                    "target": { "choice": "2", "confidence": 0.80, "probabilities": { "1": 0.45, "2": 0.50 } },
                    "is_blocked": { "noul": 0.01 }
                }
            }),
        )
        .unwrap();
        assert_eq!(
            narrow.evaluate(DEFAULT_MIN_CONFIDENCE, DEFAULT_MIN_MARGIN, DEFAULT_BLOCKED_THRESHOLD),
            Verdict::Uncertain
        );

        let blocked = parse_decision_response(
            &set,
            &json!({
                "answers": {
                    "target": { "choice": "2", "confidence": 0.95 },
                    "is_blocked": { "noul": 0.85 }
                }
            }),
        )
        .unwrap();
        assert_eq!(
            blocked.evaluate(DEFAULT_MIN_CONFIDENCE, DEFAULT_MIN_MARGIN, DEFAULT_BLOCKED_THRESHOLD),
            Verdict::Blocked
        );
    }
}
