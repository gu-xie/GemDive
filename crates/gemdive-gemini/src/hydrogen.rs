use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::live::INTERACTIONS_URL;
use crate::{extract_error_message, GeminiError, UsageDelta, MODEL_HYDROGEN_4};

#[derive(Debug, Clone)]
pub struct HydrogenRequest {
    pub goal: String,
    pub context: Option<String>,
    pub screenshot_jpeg: Vec<u8>,
    pub task_id: String,
    pub revision: u64,
    pub epoch: u64,
    pub observation_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DesktopAction {
    Move { x: f64, y: f64 },
    Click { x: f64, y: f64 },
    DoubleClick { x: f64, y: f64 },
    Scroll { dx: i32, dy: i32 },
    TypeText { text: String },
    KeyCombination { keys: Vec<String> },
    Wait { ms: u64 },
    Screenshot,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlannedAction {
    pub call_id: String,
    pub intent: String,
    pub action: DesktopAction,
    pub requires_confirmation: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct HydrogenResponse {
    pub interaction_id: String,
    pub text: Option<String>,
    pub actions: Vec<PlannedAction>,
    pub usage: UsageDelta,
}

pub fn build_hydrogen_payload(req: &HydrogenRequest) -> Value {
    let mut parts = vec![json!({
        "type": "image",
        "mime_type": "image/jpeg",
        "data": B64.encode(&req.screenshot_jpeg),
    })];
    let mut prompt = format!(
        "Goal: {}\n\
         Instructions: The latest desktop screenshot is already attached. NEVER return a screenshot action. \
         Return concrete click, double_click, type_text, key_combination, or scroll actions toward the goal \
         (for browser URL navigation, prefer Cmd+L then type_text and enter, or clicking the address bar).",
        req.goal
    );
    if let Some(ctx) = &req.context {
        prompt.push_str(&format!("\nContext: {ctx}"));
    }
    parts.push(json!({ "type": "text", "text": prompt }));

    json!({
        "model": MODEL_HYDROGEN_4,
        "store": false,
        "input": [{ "type": "user_input", "content": parts }],
        "tools": [{
            "type": "computer_use",
            "environment": "desktop",
        }],
    })
}

pub fn parse_hydrogen_response(body: &Value) -> Result<HydrogenResponse, GeminiError> {
    let interaction_id = body
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let usage = UsageDelta {
        duplex_seconds: 0,
        input_tokens: body
            .pointer("/usage/input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        output_tokens: body
            .pointer("/usage/output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    };

    let mut text_parts = Vec::new();
    let mut actions = Vec::new();

    if let Some(items) = body
        .get("steps")
        .or_else(|| body.get("outputs"))
        .and_then(Value::as_array)
    {
        for item in items {
            match item.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = item.get("text").and_then(Value::as_str) {
                        text_parts.push(t.to_string());
                    }
                }
                Some("model_output") => {
                    if let Some(content) = item.get("content").and_then(Value::as_array) {
                        for part in content {
                            if part.get("type").and_then(Value::as_str) == Some("text") {
                                if let Some(t) = part.get("text").and_then(Value::as_str) {
                                    text_parts.push(t.to_string());
                                }
                            }
                        }
                    }
                }
                Some("computer_use_call") | Some("function_call") | Some("tool_call") => {
                    if let Some(parsed) = parse_action_item(item) {
                        actions.push(parsed);
                    }
                }
                _ => {}
            }
        }
    }

    Ok(HydrogenResponse {
        interaction_id,
        text: if text_parts.is_empty() {
            None
        } else {
            Some(text_parts.join("\n"))
        },
        actions,
        usage,
    })
}

fn parse_action_item(item: &Value) -> Option<PlannedAction> {
    let call_id = item
        .get("id")
        .or_else(|| item.get("call_id"))
        .and_then(Value::as_str)
        .unwrap_or("cu-0")
        .to_string();
    let args = item
        .get("arguments")
        .or_else(|| item.get("action"))
        .unwrap_or(item);
    let kind = args
        .get("type")
        .or_else(|| item.get("name"))
        .and_then(Value::as_str)?;
    let intent = args
        .get("intent")
        .or_else(|| item.get("intent"))
        .and_then(Value::as_str)
        .unwrap_or(kind)
        .to_string();
    let requires_confirmation = item
        .pointer("/safety_decision/decision")
        .and_then(Value::as_str)
        .is_some_and(|d| d.eq_ignore_ascii_case("require_confirmation"));

    let num = |k: &str| args.get(k).and_then(Value::as_f64);
    let action = match kind {
        "click" | "left_click" => DesktopAction::Click {
            x: num("x")?,
            y: num("y")?,
        },
        "double_click" => DesktopAction::DoubleClick {
            x: num("x")?,
            y: num("y")?,
        },
        "move" | "hover" | "mouse_move" => DesktopAction::Move {
            x: num("x")?,
            y: num("y")?,
        },
        "scroll" => DesktopAction::Scroll {
            dx: args.get("dx").and_then(Value::as_i64).unwrap_or(0) as i32,
            dy: args.get("dy").and_then(Value::as_i64).unwrap_or(-320) as i32,
        },
        "type_text" | "type" => DesktopAction::TypeText {
            text: args.get("text").and_then(Value::as_str)?.to_string(),
        },
        "key_combination" | "hotkey" => {
            let keys = args
                .get("keys")
                .and_then(Value::as_array)?
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect();
            DesktopAction::KeyCombination { keys }
        }
        "wait" => DesktopAction::Wait {
            ms: args.get("ms").and_then(Value::as_u64).unwrap_or(500),
        },
        "screenshot" => DesktopAction::Screenshot,
        _ => return None,
    };

    Some(PlannedAction {
        call_id,
        intent,
        action,
        requires_confirmation,
    })
}

/// Calls `POST /v1beta/interactions` with `gemini-4-hydrogen` and `computer_use`.
pub async fn plan_step(api_key: &str, req: &HydrogenRequest) -> Result<HydrogenResponse, GeminiError> {
    if api_key.trim().is_empty() {
        return Err(GeminiError::MissingApiKey);
    }
    let resp = crate::live::shared_http_client()
        .post(INTERACTIONS_URL)
        .timeout(Duration::from_secs(30))
        .header("x-goog-api-key", api_key)
        .json(&build_hydrogen_payload(req))
        .send()
        .await
        .map_err(|e| GeminiError::Http(e.to_string()))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let detail = extract_error_message(&text);
        return Err(GeminiError::Http(if detail.is_empty() {
            status.to_string()
        } else {
            format!("{status}: {detail}")
        }));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| GeminiError::Protocol(e.to_string()))?;
    parse_hydrogen_response(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_parses_hydrogen_desktop_actions() {
        let req = HydrogenRequest {
            goal: "Click Overdue".into(),
            context: Some("Safari".into()),
            screenshot_jpeg: vec![0xff, 0xd8, 0xff],
            task_id: "t-1".into(),
            revision: 2,
            epoch: 5,
            observation_id: "o-1".into(),
        };
        let payload = build_hydrogen_payload(&req);
        assert_eq!(payload["model"], MODEL_HYDROGEN_4);
        assert_eq!(payload["store"], false);
        assert_eq!(payload["input"][0]["type"], "user_input");
        assert_eq!(payload["tools"][0]["environment"], "desktop");
        let prompt_text = payload["input"][0]["content"][1]["text"].as_str().unwrap();
        assert!(prompt_text.contains("NEVER return a screenshot action"));

        let resp = parse_hydrogen_response(&json!({
            "id": "int-h1",
            "usage": { "input_tokens": 1200, "output_tokens": 80 },
            "steps": [
                {
                    "type": "model_output",
                    "content": [{ "type": "text", "text": "Clicking Overdue." }]
                },
                {
                    "type": "computer_use_call",
                    "id": "call-1",
                    "action": { "type": "click", "x": 500, "y": 250, "intent": "Filter overdue" },
                    "safety_decision": { "decision": "require_confirmation" }
                }
            ]
        }))
        .unwrap();
        assert_eq!(resp.interaction_id, "int-h1");
        assert_eq!(resp.usage.input_tokens, 1200);
        assert_eq!(resp.actions.len(), 1);
        assert!(resp.actions[0].requires_confirmation);
        assert_eq!(
            resp.actions[0].action,
            DesktopAction::Click { x: 500.0, y: 250.0 }
        );
    }
}
