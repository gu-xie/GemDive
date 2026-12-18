use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, warn};

use crate::{GeminiError, MODEL_DUPLEX_1, MODEL_LIVE_1};

pub const INTERACTIONS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/interactions";
pub const LIVE_WS_URL: &str = "wss://generativelanguage.googleapis.com/v1beta/interactions/live";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LiveModel {
    Duplex1,
    Live1,
}

impl LiveModel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Duplex1 => MODEL_DUPLEX_1,
            Self::Live1 => MODEL_LIVE_1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LiveConfig {
    pub model: LiveModel,
    pub api_key: String,
    pub system_instruction: String,
    /// Optional silent create-time seed (e.g. approved brief + verified progress
    /// when handing off from Duplex 1 to Live 1 or after reconnection expiry).
    pub seed_context: Option<String>,
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            model: LiveModel::Duplex1,
            api_key: String::new(),
            system_instruction: DEFAULT_SYSTEM_INSTRUCTION.into(),
            seed_context: None,
        }
    }
}

pub const DEFAULT_SYSTEM_INSTRUCTION: &str =
    "You are GemDive, a voice-controlled desktop assistant running locally on macOS. \
     Be concise and conversational. Never claim an action succeeded until Rust reports \
     a verified result. Ask about missing or consequential choices one at a time.";

#[derive(Debug, Clone, PartialEq)]
pub enum LiveOutbound {
    AudioChunk(Vec<u8>),
    VideoFrame(Vec<u8>),
    TextTurn(String),
    ToolResult { call_id: String, output: Value },
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LiveInbound {
    SessionReady {
        interaction_id: String,
    },
    AudioDelta {
        pcm24k_le: Vec<u8>,
    },
    UserTranscript {
        text: String,
        is_final: bool,
    },
    ModelTranscript {
        text: String,
        is_final: bool,
    },
    ToolCall {
        call_id: String,
        name: String,
        arguments: Value,
    },
    RequiresReconnection {
        interaction_id: Option<String>,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
    },
    Closed {
        reason: String,
    },
    Error {
        message: String,
    },
}

/// Tool declarations exposed to Gemini Live per `docs/architecture.html`.
pub fn gemdive_tool_declarations() -> Vec<Value> {
    vec![
        json!({
            "name": "preview_target",
            "description": "Highlight a candidate control on screen without moving the user's cursor.",
            "parameters": {
                "type": "object",
                "properties": {
                    "label": { "type": "string" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "width": { "type": "number" },
                    "height": { "type": "number" }
                },
                "required": ["label", "x", "y"]
            }
        }),
        json!({
            "name": "request_step",
            "description": "Request one typed desktop action within the active approved brief.",
            "parameters": {
                "type": "object",
                "properties": {
                    "label": { "type": "string" },
                    "action": { "type": "object" },
                    "effect": { "type": "string", "enum": ["read", "navigate", "edit", "send", "pay", "delete"] },
                    "expected_result": { "type": "string" }
                },
                "required": ["label", "action", "effect", "expected_result"]
            }
        }),
        json!({
            "name": "propose_task",
            "description": "Propose a structured task brief for explicit user approval before acting.",
            "parameters": {
                "type": "object",
                "properties": {
                    "goal": { "type": "string" },
                    "allowed_apps": { "type": "array", "items": { "type": "string" } },
                    "prohibited": { "type": "array", "items": { "type": "string" } },
                    "success_check": { "type": "string" }
                },
                "required": ["goal", "success_check"]
            }
        }),
        json!({
            "name": "revise_task",
            "description": "Revise the active task brief (revokes the prior grant until re-approved).",
            "parameters": {
                "type": "object",
                "properties": {
                    "goal": { "type": "string" },
                    "allowed_apps": { "type": "array", "items": { "type": "string" } },
                    "success_check": { "type": "string" }
                },
                "required": ["goal"]
            }
        }),
        json!({
            "name": "get_status",
            "description": "Read the current verified task status and mode.",
            "parameters": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "request_pause",
            "description": "Pause further desktop actions while keeping the conversation open.",
            "parameters": {
                "type": "object",
                "properties": { "reason": { "type": "string" } }
            }
        }),
    ]
}

/// Builds the `POST /v1beta/interactions` request body (`store: false`).
pub fn build_create_payload(cfg: &LiveConfig) -> Value {
    let mut body = json!({
        "model": cfg.model.as_str(),
        "store": false,
        "system_instruction": cfg.system_instruction,
        "tools": [{ "function_declarations": gemdive_tool_declarations() }],
        "response_modalities": ["audio"],
    });
    if let Some(seed) = &cfg.seed_context {
        body["input"] = json!([{
            "role": "user",
            "input_mode": "silent",
            "content": [{ "type": "text", "text": seed }]
        }]);
    }
    body
}

/// Serializes an outbound event for the Live Interactions WebSocket.
pub fn encode_outbound(ev: &LiveOutbound) -> Option<Value> {
    match ev {
        LiveOutbound::AudioChunk(pcm) => Some(json!({
            "type": "input.audio.append",
            "mime_type": "audio/pcm;rate=16000",
            "data": B64.encode(pcm),
        })),
        LiveOutbound::VideoFrame(jpeg) => Some(json!({
            "type": "input.image.append",
            "mime_type": "image/jpeg",
            "data": B64.encode(jpeg),
        })),
        LiveOutbound::TextTurn(text) => Some(json!({
            "type": "input.text",
            "text": text,
        })),
        LiveOutbound::ToolResult { call_id, output } => Some(json!({
            "type": "tool.result",
            "call_id": call_id,
            "output": output,
        })),
        LiveOutbound::Close => None,
    }
}

/// Parses an inbound JSON frame from the Live Interactions WebSocket.
pub fn parse_inbound(raw: &str) -> Option<LiveInbound> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let kind = v.get("type")?.as_str()?;
    match kind {
        "interaction.created" | "interaction.ready" | "session.ready" => {
            let id = v
                .pointer("/interaction/id")
                .or_else(|| v.get("interaction_id"))
                .or_else(|| v.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            Some(LiveInbound::SessionReady { interaction_id: id })
        }
        "output.audio.delta" | "response.audio.delta" => {
            let data = v.get("delta").or_else(|| v.get("data")).and_then(Value::as_str)?;
            let bytes = B64.decode(data).ok()?;
            Some(LiveInbound::AudioDelta { pcm24k_le: bytes })
        }
        "input.transcript.delta" | "input.transcript.done" => {
            let text = v.get("delta").or_else(|| v.get("text")).and_then(Value::as_str)?;
            Some(LiveInbound::UserTranscript {
                text: text.to_string(),
                is_final: kind.ends_with(".done"),
            })
        }
        "output.transcript.delta" | "output.transcript.done" => {
            let text = v.get("delta").or_else(|| v.get("text")).and_then(Value::as_str)?;
            Some(LiveInbound::ModelTranscript {
                text: text.to_string(),
                is_final: kind.ends_with(".done"),
            })
        }
        "tool.call" | "function_call" => {
            let call_id = v.get("call_id").or_else(|| v.get("id")).and_then(Value::as_str)?;
            let name = v.get("name").and_then(Value::as_str)?;
            let arguments = v
                .get("arguments")
                .or_else(|| v.get("args"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            Some(LiveInbound::ToolCall {
                call_id: call_id.to_string(),
                name: name.to_string(),
                arguments,
            })
        }
        "interaction.requires_reconnection" => {
            let id = v
                .pointer("/interaction/id")
                .or_else(|| v.get("interaction_id"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            Some(LiveInbound::RequiresReconnection { interaction_id: id })
        }
        "usage.update" | "response.done" | "interaction.updated" => {
            let input_tokens = v
                .pointer("/usage/input_tokens")
                .or_else(|| v.pointer("/response/usage/input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output_tokens = v
                .pointer("/usage/output_tokens")
                .or_else(|| v.pointer("/response/usage/output_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if input_tokens > 0 || output_tokens > 0 {
                Some(LiveInbound::Usage {
                    input_tokens,
                    output_tokens,
                })
            } else {
                None
            }
        }
        "error" => {
            let msg = v
                .pointer("/error/message")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown live error")
                .to_string();
            Some(LiveInbound::Error { message: msg })
        }
        _ => None,
    }
}

/// Active Gemini Live Interactions WebSocket session.
#[derive(Clone)]
pub struct LiveSession {
    model: LiveModel,
    interaction_id: String,
    tx: mpsc::Sender<LiveOutbound>,
}

impl LiveSession {
    pub fn model(&self) -> LiveModel {
        self.model
    }

    pub fn interaction_id(&self) -> &str {
        &self.interaction_id
    }

    /// Creates a new `store: false` interaction and opens its Live WebSocket.
    pub async fn connect(
        cfg: LiveConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<LiveInbound>), GeminiError> {
        if cfg.api_key.trim().is_empty() {
            return Err(GeminiError::MissingApiKey);
        }
        let client = reqwest::Client::new();
        let resp = client
            .post(INTERACTIONS_URL)
            .header("x-goog-api-key", &cfg.api_key)
            .json(&build_create_payload(&cfg))
            .send()
            .await
            .map_err(|e| GeminiError::Http(e.to_string()))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(GeminiError::Http(format!("{status}: {text}")));
        }

        let created: Value = resp
            .json()
            .await
            .map_err(|e| GeminiError::Protocol(e.to_string()))?;
        let interaction_id = created
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| GeminiError::Protocol("missing interaction id".into()))?
            .to_string();
        let token = created
            .get("auth_token")
            .and_then(Value::as_str)
            .map(ToString::to_string);

        Self::attach(cfg.model, &cfg.api_key, token.as_deref(), interaction_id).await
    }

    /// Reconnects to an existing interaction ID after `interaction.requires_reconnection`.
    pub async fn reconnect(
        model: LiveModel,
        api_key: &str,
        interaction_id: String,
    ) -> Result<(Self, mpsc::UnboundedReceiver<LiveInbound>), GeminiError> {
        Self::attach(model, api_key, None, interaction_id).await
    }

    async fn attach(
        model: LiveModel,
        api_key: &str,
        auth_token: Option<&str>,
        interaction_id: String,
    ) -> Result<(Self, mpsc::UnboundedReceiver<LiveInbound>), GeminiError> {
        let url = format!("{LIVE_WS_URL}?interaction_id={interaction_id}");
        let mut req = url
            .into_client_request()
            .map_err(|e| GeminiError::WebSocket(e.to_string()))?;
        if let Some(tok) = auth_token {
            req.headers_mut().insert(
                "Authorization",
                format!("Bearer {tok}")
                    .parse()
                    .map_err(|_| GeminiError::Protocol("invalid auth token header".into()))?,
            );
        } else {
            req.headers_mut().insert(
                "x-goog-api-key",
                api_key
                    .parse()
                    .map_err(|_| GeminiError::Protocol("invalid API key header".into()))?,
            );
        }

        let (ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| GeminiError::WebSocket(e.to_string()))?;
        let (mut sink, mut stream) = ws.split();

        let (out_tx, mut out_rx) = mpsc::channel::<LiveOutbound>(128);
        let (in_tx, in_rx) = mpsc::unbounded_channel::<LiveInbound>();

        let _ = in_tx.send(LiveInbound::SessionReady {
            interaction_id: interaction_id.clone(),
        });

        tokio::spawn(async move {
            while let Some(ev) = out_rx.recv().await {
                if matches!(ev, LiveOutbound::Close) {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
                if let Some(payload) = encode_outbound(&ev) {
                    if let Err(err) = sink.send(Message::Text(payload.to_string().into())).await {
                        warn!(%err, "failed to send live WS message");
                        break;
                    }
                }
            }
        });

        tokio::spawn(async move {
            while let Some(msg) = stream.next().await {
                match msg {
                    Ok(Message::Text(txt)) => {
                        if let Some(parsed) = parse_inbound(&txt) {
                            let _ = in_tx.send(parsed);
                        } else {
                            debug!(payload = %txt, "ignored unrecognized live event");
                        }
                    }
                    Ok(Message::Close(frame)) => {
                        let reason = frame
                            .map(|f| f.reason.to_string())
                            .unwrap_or_else(|| "closed".into());
                        let _ = in_tx.send(LiveInbound::Closed { reason });
                        break;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        let _ = in_tx.send(LiveInbound::Error {
                            message: err.to_string(),
                        });
                        break;
                    }
                }
            }
        });

        Ok((
            Self {
                model,
                interaction_id,
                tx: out_tx,
            },
            in_rx,
        ))
    }

    pub async fn send(&self, ev: LiveOutbound) -> Result<(), GeminiError> {
        if self.model == LiveModel::Duplex1 && matches!(ev, LiveOutbound::TextTurn(_)) {
            return Err(GeminiError::TypedTurnUnsupportedInDuplex);
        }
        self.tx.send(ev).await.map_err(|_| GeminiError::Closed)
    }

    pub fn try_send(&self, ev: LiveOutbound) {
        if self.model == LiveModel::Duplex1 && matches!(ev, LiveOutbound::TextTurn(_)) {
            return;
        }
        let _ = self.tx.try_send(ev);
    }

    pub fn close(&self) {
        let _ = self.tx.try_send(LiveOutbound::Close);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_payload_sets_store_false_and_tools() {
        let cfg = LiveConfig {
            model: LiveModel::Duplex1,
            api_key: "test".into(),
            seed_context: Some("Brief: filter overdue invoices".into()),
            ..LiveConfig::default()
        };
        let payload = build_create_payload(&cfg);
        assert_eq!(payload["model"], MODEL_DUPLEX_1);
        assert_eq!(payload["store"], false);
        assert_eq!(payload["input"][0]["input_mode"], "silent");
        let decls = payload["tools"][0]["function_declarations"].as_array().unwrap();
        assert_eq!(decls.len(), 6);
    }

    #[test]
    fn encodes_and_parses_live_frames() {
        let audio = encode_outbound(&LiveOutbound::AudioChunk(vec![1, 2, 3, 4])).unwrap();
        assert_eq!(audio["type"], "input.audio.append");
        assert_eq!(audio["data"], B64.encode([1, 2, 3, 4]));

        let parsed_audio = parse_inbound(&json!({
            "type": "output.audio.delta",
            "delta": B64.encode([9, 8, 7, 6])
        })
        .to_string());
        assert_eq!(
            parsed_audio,
            Some(LiveInbound::AudioDelta {
                pcm24k_le: vec![9, 8, 7, 6]
            })
        );

        let parsed_tool = parse_inbound(&json!({
            "type": "tool.call",
            "call_id": "c-1",
            "name": "get_status",
            "arguments": {}
        })
        .to_string());
        assert_eq!(
            parsed_tool,
            Some(LiveInbound::ToolCall {
                call_id: "c-1".into(),
                name: "get_status".into(),
                arguments: json!({})
            })
        );

        let parsed_reconn = parse_inbound(&json!({
            "type": "interaction.requires_reconnection",
            "interaction_id": "int-42"
        })
        .to_string());
        assert_eq!(
            parsed_reconn,
            Some(LiveInbound::RequiresReconnection {
                interaction_id: Some("int-42".into())
            })
        );
    }

    #[tokio::test]
    async fn duplex_rejects_mid_session_typed_turn() {
        let (tx, _rx) = mpsc::channel(4);
        let session = LiveSession {
            model: LiveModel::Duplex1,
            interaction_id: "int-1".into(),
            tx,
        };
        let err = session.send(LiveOutbound::TextTurn("hi".into())).await.unwrap_err();
        assert!(matches!(err, GeminiError::TypedTurnUnsupportedInDuplex));
    }
}
