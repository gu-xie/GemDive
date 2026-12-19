use crate::live::shared_http_client;
use std::collections::HashMap;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::{GeminiError, UsageDelta, MODEL_DECISION_2};

pub const DECISIONS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/decisions";

/// Default minimum probability margin between top-1 and top-2 options before
/// accepting a Decision 2 target match (otherwise return `Uncertain`).
pub const DEFAULT_MIN_MARGIN: f64 = 0.25;
pub const DEFAULT_MIN_CONFIDENCE: f64 = 0.65;
pub const DEFAULT_BLOCKED_THRESHOLD: f64 = 0.5;

/// Gemini Decisions API enforces 2..=255 options per `choice` question.
pub const MAX_CHOICE_OPTIONS: usize = 255;

/// Wraps raw mono 16-bit little-endian PCM bytes in a minimal 44-byte RIFF/WAVE
/// header so it can be sent directly to `gemini-decision-2` as `audio/wav`.
pub fn pcm16le_to_wav(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = pcm.len().min(u32::MAX as usize - 36) as u32;
    let riff_len = 36 + data_len;
    let byte_rate = sample_rate.saturating_mul(2);
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&pcm[..data_len as usize]);
    out
}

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

fn top_margin(choice: Option<&str>, scores: &HashMap<String, f64>) -> f64 {
    let Some(winner) = choice else {
        return 0.0;
    };
    let mut sorted: Vec<(&str, f64)> = scores.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    sorted.sort_by(|a, b| b.1.total_cmp(&a.1));
    match sorted.first() {
        Some((top_id, top_score)) if *top_id == winner => {
            let second = sorted.get(1).map_or(0.0, |(_, s)| *s);
            (top_score - second).max(0.0)
        }
        Some(_) => 0.0,
        None => 1.0,
    }
}

fn parse_usage(body: &Value) -> UsageDelta {
    let input_tokens = body
        .pointer("/usage/total_input_tokens")
        .or_else(|| body.pointer("/usage/input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = body
        .pointer("/usage/total_output_tokens")
        .or_else(|| body.pointer("/usage/output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    UsageDelta {
        duplex_seconds: 0,
        input_tokens,
        output_tokens,
    }
}

fn parse_choice_answer(val: &Value) -> (Option<String>, f64, HashMap<String, f64>) {
    let choice = val
        .get("choice")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let confidence = val.get("confidence").and_then(Value::as_f64).unwrap_or(0.0);
    let mut scores = HashMap::new();
    if let Some(obj) = val
        .get("probabilities")
        .or_else(|| val.get("scores"))
        .and_then(Value::as_object)
    {
        for (k, v) in obj {
            if let Some(f) = v.as_f64() {
                scores.insert(k.clone(), f);
            }
        }
    }
    (choice, confidence, scores)
}

async fn post_decision(api_key: &str, payload: &Value) -> Result<Value, GeminiError> {
    if api_key.trim().is_empty() {
        return Err(GeminiError::MissingApiKey);
    }
    let resp = shared_http_client()
        .post(DECISIONS_URL)
        .timeout(Duration::from_millis(2500))
        .header("x-goog-api-key", api_key)
        .json(payload)
        .send()
        .await
        .map_err(|e| GeminiError::Http(e.to_string()))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(GeminiError::Http(format!("{status}: {text}")));
    }
    resp.json::<Value>()
        .await
        .map_err(|e| GeminiError::Protocol(e.to_string()))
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
        if !self.scores.is_empty() && top_margin(Some(winner), &self.scores) < min_margin {
            return Verdict::Uncertain;
        }
        Verdict::Selected(winner.to_string())
    }
}

pub fn build_decision_payload(set: &CandidateSet, marked_jpeg: &[u8]) -> Value {
    let mut criteria = Map::new();
    for c in set.controls.iter().take(MAX_CHOICE_OPTIONS - 2) {
        criteria.insert(c.id.clone(), json!(format!("{} ({})", c.label, c.context)));
    }
    criteria.insert(
        "none".into(),
        json!("None of the listed controls matches the goal."),
    );
    criteria.insert(
        "ambiguous".into(),
        json!("Multiple listed controls equally fit the goal."),
    );

    let catalog = set
        .controls
        .iter()
        .take(MAX_CHOICE_OPTIONS - 2)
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
                "instructions": "Select the control ID matching the user's goal, 'none' if absent, or 'ambiguous' if multiple fit.",
                "criteria": criteria,
            },
            "is_blocked": {
                "type": "noul",
                "instructions": "Is the target obscured by a modal dialog, permission prompt, or sign-in screen?",
            }
        }
    })
}

pub fn parse_decision_response(
    set: &CandidateSet,
    body: &Value,
) -> Result<DecisionResult, GeminiError> {
    let target = body
        .pointer("/answers/target")
        .ok_or_else(|| GeminiError::Protocol("missing answers.target".into()))?;
    let blocked = body
        .pointer("/answers/is_blocked/noul")
        .and_then(Value::as_f64)
        .unwrap_or(1.0); // fail closed
    let (choice, confidence, scores) = parse_choice_answer(target);
    Ok(DecisionResult {
        frame_id: set.frame_id.clone(),
        epoch: set.epoch,
        revision: set.revision,
        choice,
        scores,
        blocked_probability: blocked,
        confidence,
        usage: parse_usage(body),
    })
}

/// Calls `POST /v1beta/decisions` with a shared keep-alive client. Fails closed on error.
pub async fn rank_candidates(
    api_key: &str,
    set: &CandidateSet,
    marked_jpeg: &[u8],
) -> Result<DecisionResult, GeminiError> {
    let body = post_decision(api_key, &build_decision_payload(set, marked_jpeg)).await?;
    parse_decision_response(set, &body)
}

/// Result of direct audio-to-command classification (no ASR, zero output tokens).
#[derive(Debug, Clone, PartialEq)]
pub struct AudioCommandResult {
    pub choice: String,
    pub confidence: f64,
    pub margin: f64,
    pub is_command_prob: f64,
    pub usage: UsageDelta,
}

pub fn build_audio_command_payload(
    wav_bytes: &[u8],
    controls: &[CandidateControl],
    has_multi_display: bool,
) -> Value {
    let mut criteria = Map::new();
    for (k, desc) in [
        ("key:up", "up / go up / move up / press up arrow"),
        ("key:down", "down / go down / move down / press down arrow"),
        ("key:left", "left / go left / move left / press left arrow"),
        ("key:right", "right / go right / move right / press right arrow"),
        ("key:space", "space / press space / spacebar"),
        ("key:enter", "enter / return / press enter"),
        ("key:tab", "tab / next field"),
        ("key:backspace", "backspace / delete"),
        ("scroll:down", "scroll down / page down"),
        ("scroll:up", "scroll up / page up"),
        ("scroll:left", "scroll left"),
        ("scroll:right", "scroll right"),
        ("key:cmd+t", "new tab"),
        ("key:cmd+w", "close tab"),
        ("key:cmd+r", "refresh / reload"),
        ("key:cmd+z", "undo"),
        ("key:cmd+c", "copy"),
        ("key:cmd+v", "paste"),
        ("key:cmd+[", "go back / back"),
        ("key:cmd+]", "go forward / forward"),
        ("mode:talk", "switch to talk mode / talk mode"),
        ("mode:watch", "switch to watch mode / watch mode"),
        ("mode:do", "switch to do mode / do mode"),
        ("stop", "stop / cancel / abort / halt"),
        ("pause", "pause / wait / hold on"),
        ("resume", "resume / continue / keep going"),
        ("none", "none of the above, silence, noise, or general conversation"),
    ] {
        criteria.insert(k.into(), json!(desc));
    }
    if has_multi_display {
        criteria.insert(
            "screen:next".into(),
            json!("switch screen / other screen / next monitor / other display"),
        );
    }
    let room = MAX_CHOICE_OPTIONS.saturating_sub(criteria.len());
    let mut catalog = String::new();
    for c in controls.iter().take(room) {
        let key = format!("click:{}", c.id);
        criteria.insert(key.clone(), json!(format!("Click {} ({})", c.label, c.context)));
        catalog.push_str(&format!("[{key}] {} ({})\n", c.label, c.context));
    }

    let mut inputs = vec![json!({
        "type": "audio",
        "mime_type": "audio/wav",
        "data": B64.encode(wav_bytes),
    })];
    if !catalog.is_empty() {
        inputs.push(json!({
            "type": "text",
            "text": format!("Visible controls in the active window:\n{catalog}"),
        }));
    }

    json!({
        "model": MODEL_DECISION_2,
        "input": inputs,
        "questions": {
            "command": {
                "type": "choice",
                "instructions": "Which single desktop or mode command did the speaker explicitly issue? Pick 'none' for silence, noise, hesitation, or conversation.",
                "criteria": criteria,
            },
            "is_command": {
                "type": "noul",
                "instructions": "Is the speaker clearly issuing a direct desktop, navigation, or mode command?",
            }
        }
    })
}

/// Classifies a raw 16 kHz mono WAV utterance directly into a desktop command
/// or visible AX control click with zero ASR and zero output tokens.
pub async fn decide_audio_action(
    api_key: &str,
    wav_bytes: &[u8],
    controls: &[CandidateControl],
    has_multi_display: bool,
) -> Result<AudioCommandResult, GeminiError> {
    let payload = build_audio_command_payload(wav_bytes, controls, has_multi_display);
    let body = post_decision(api_key, &payload).await?;
    let cmd = body
        .pointer("/answers/command")
        .ok_or_else(|| GeminiError::Protocol("missing answers.command".into()))?;
    let (choice_opt, confidence, scores) = parse_choice_answer(cmd);
    let margin = top_margin(choice_opt.as_deref(), &scores);
    let is_command_prob = body
        .pointer("/answers/is_command/noul")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    Ok(AudioCommandResult {
        choice: choice_opt.unwrap_or_else(|| "none".into()),
        confidence,
        margin,
        is_command_prob,
        usage: parse_usage(&body),
    })
}

/// Single step of a `jevdrive`-style multi-step Decision 2 navigation loop.
#[derive(Debug, Clone, PartialEq)]
pub struct GoalStepResult {
    pub choice: String,
    pub confidence: f64,
    pub margin: f64,
    pub done_prob: f64,
    pub blocked_prob: f64,
    pub usage: UsageDelta,
}

pub fn build_goal_step_payload(
    goal: &str,
    history: &[String],
    controls: &[CandidateControl],
    marked_jpeg: Option<&[u8]>,
) -> Value {
    let mut criteria = Map::new();
    let mut catalog = String::new();
    for c in controls.iter().take(MAX_CHOICE_OPTIONS - 3) {
        criteria.insert(c.id.clone(), json!(format!("Click {} ({})", c.label, c.context)));
        catalog.push_str(&format!("[{}] {} ({})\n", c.id, c.label, c.context));
    }
    criteria.insert(
        "scroll:down".into(),
        json!("Scroll down to reveal more controls or content."),
    );
    criteria.insert(
        "scroll:up".into(),
        json!("Scroll up to reveal earlier controls or content."),
    );
    criteria.insert(
        "handoff".into(),
        json!("None of the listed options moves toward the goal, typing is required, or the goal is already reached."),
    );

    let hist = if history.is_empty() {
        "(none yet)".to_string()
    } else {
        history.join(" -> ")
    };
    let mut inputs = Vec::new();
    if let Some(jpeg) = marked_jpeg {
        inputs.push(json!({
            "type": "image",
            "mime_type": "image/jpeg",
            "data": B64.encode(jpeg),
        }));
    }
    inputs.push(json!({
        "type": "text",
        "text": format!(
            "Goal: {goal}\nActions taken so far: {hist}\nVisible controls:\n{catalog}"
        ),
    }));

    json!({
        "model": MODEL_DECISION_2,
        "input": inputs,
        "questions": {
            "next": {
                "type": "choice",
                "instructions": "Which listed option is the next step toward the goal given the actions already taken and visible controls? Pick 'handoff' if unsure, if typing is needed, or if already done.",
                "criteria": criteria,
            },
            "done": {
                "type": "noul",
                "instructions": "Has the user's goal already been reached in the current window?",
            },
            "is_blocked": {
                "type": "noul",
                "instructions": "Is a modal dialog, permission prompt, or sign-in screen blocking progress?",
            }
        }
    })
}

/// Evaluates the next navigation step + completion + blocked state in a single
/// zero-output-token `gemini-decision-2` call (~150 ms text-only).
pub async fn decide_goal_step(
    api_key: &str,
    goal: &str,
    history: &[String],
    controls: &[CandidateControl],
    marked_jpeg: Option<&[u8]>,
) -> Result<GoalStepResult, GeminiError> {
    let payload = build_goal_step_payload(goal, history, controls, marked_jpeg);
    let body = post_decision(api_key, &payload).await?;
    let next = body
        .pointer("/answers/next")
        .ok_or_else(|| GeminiError::Protocol("missing answers.next".into()))?;
    let (choice_opt, confidence, scores) = parse_choice_answer(next);
    let margin = top_margin(choice_opt.as_deref(), &scores);
    let done_prob = body
        .pointer("/answers/done/noul")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let blocked_prob = body
        .pointer("/answers/is_blocked/noul")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    Ok(GoalStepResult {
        choice: choice_opt.unwrap_or_else(|| "handoff".into()),
        confidence,
        margin,
        done_prob,
        blocked_prob,
        usage: parse_usage(&body),
    })
}

/// Action directive derived from a multimodal `gemini-decision-2` task
/// completion check. Drives the closed-loop verify-and-act engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveDirective {
    /// Screenshot visibly confirms the requested task is complete.
    VerifiedComplete,
    /// Click a visible Accessibility control (1-based ID string).
    ClickControl(String),
    /// Scroll down to reveal more controls or content.
    ScrollDown,
    /// Scroll up to reveal earlier controls or content.
    ScrollUp,
    /// Press Return/Enter to submit a focused URL, search box, or form.
    PressEnter,
    /// Task is not yet complete and requires visual planning / typing / navigation.
    EscalateToPlanner,
    /// Progress is blocked by a modal dialog, sign-in, CAPTCHA, or error.
    Blocked,
}

/// Result of a single multimodal `gemini-decision-2` verify-and-drive pass
/// combining the live screenshot, goal/success criteria, action history, and
/// visible Accessibility controls.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskCompletionCheck {
    pub next_choice: String,
    pub confidence: f64,
    pub margin: f64,
    pub done_prob: f64,
    pub blocked_prob: f64,
    pub usage: UsageDelta,
}

impl TaskCompletionCheck {
    /// Translates calibrated Decision 2 probabilities into the next closed-loop
    /// directive. Fails closed on blockers, confirms completion only when
    /// `done_prob >= 0.80 && blocked_prob < 0.50`, and escalates to visual
    /// planning whenever the task is incomplete and no single AX click is
    /// confident enough.
    pub fn directive(&self) -> DriveDirective {
        if self.blocked_prob >= 0.60 || self.next_choice == "blocked" {
            return DriveDirective::Blocked;
        }
        if self.done_prob >= 0.80 && self.blocked_prob < 0.50 {
            return DriveDirective::VerifiedComplete;
        }
        if self.next_choice == "plan" {
            return DriveDirective::EscalateToPlanner;
        }
        let confident = self.confidence >= 0.55 && self.margin >= 0.15;
        if confident {
            match self.next_choice.as_str() {
                "scroll:down" => return DriveDirective::ScrollDown,
                "scroll:up" => return DriveDirective::ScrollUp,
                "key:enter" => return DriveDirective::PressEnter,
                "done" => {
                    // Choice said done without meeting noul threshold: escalate or re-check.
                    return DriveDirective::EscalateToPlanner;
                }
                id if id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty() => {
                    return DriveDirective::ClickControl(id.to_string());
                }
                _ => {}
            }
        }
        DriveDirective::EscalateToPlanner
    }
}

/// Builds a multimodal `POST /v1beta/decisions` request that inspects a live
/// JPEG screenshot alongside the goal, optional success check, action history,
/// and any visible AX controls to both verify task completion AND select the
/// next follow-up action in one zero-output-token pass.
pub fn build_task_verify_and_drive_payload(
    goal: &str,
    success_check: Option<&str>,
    history: &[String],
    controls: &[CandidateControl],
    screenshot_jpeg: &[u8],
) -> Value {
    let mut criteria = Map::new();
    let mut catalog = String::new();
    // Reserve 6 slots for done, scroll:down, scroll:up, key:enter, plan, blocked.
    for c in controls.iter().take(MAX_CHOICE_OPTIONS - 6) {
        criteria.insert(c.id.clone(), json!(format!("Click {} ({})", c.label, c.context)));
        catalog.push_str(&format!("[{}] {} ({})\n", c.id, c.label, c.context));
    }
    criteria.insert(
        "done".into(),
        json!("The screenshot visibly confirms the requested task is completely finished."),
    );
    criteria.insert(
        "scroll:down".into(),
        json!("Scroll down to reveal more content or controls needed for the task."),
    );
    criteria.insert(
        "scroll:up".into(),
        json!("Scroll up to reveal earlier content or controls needed for the task."),
    );
    criteria.insert(
        "key:enter".into(),
        json!("Press Enter/Return to submit a focused URL, search query, or dialog."),
    );
    criteria.insert(
        "plan".into(),
        json!("Task is NOT finished yet and needs typing, URL navigation, app launch, or visual click coordinates not listed in visible controls."),
    );
    criteria.insert(
        "blocked".into(),
        json!("Blocked by a sign-in prompt, permission dialog, CAPTCHA, or unrecoverable error."),
    );

    let hist = if history.is_empty() {
        "(none yet)".to_string()
    } else {
        history.join(" -> ")
    };
    let check_line = success_check
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("\nSuccess criteria: {s}"))
        .unwrap_or_default();
    let controls_block = if catalog.is_empty() {
        "(no Accessibility controls exposed; use 'plan' for visual actions if not done)".to_string()
    } else {
        catalog
    };

    json!({
        "model": MODEL_DECISION_2,
        "input": [
            {
                "type": "image",
                "mime_type": "image/jpeg",
                "data": B64.encode(screenshot_jpeg),
            },
            {
                "type": "text",
                "text": format!(
                    "Goal: {goal}{check_line}\nActions taken so far: {hist}\nVisible controls:\n{controls_block}"
                ),
            }
        ],
        "questions": {
            "done": {
                "type": "noul",
                "instructions": "Looking at the screenshot, has the user's requested task/goal been visibly completed?",
            },
            "is_blocked": {
                "type": "noul",
                "instructions": "Is a modal dialog, permission prompt, CAPTCHA, or sign-in screen blocking progress?",
            },
            "next": {
                "type": "choice",
                "instructions": "Look at the screenshot and choose the next action to drive the task to completion. Pick 'done' ONLY if the screenshot visibly proves the goal is finished; pick a control ID, scroll, or key:enter if that clearly advances the task; pick 'plan' if the task is not done and needs typing, navigation, or visual clicking; pick 'blocked' if user intervention is required.",
                "criteria": criteria,
            }
        }
    })
}

pub fn parse_task_verify_and_drive_response(
    body: &Value,
) -> Result<TaskCompletionCheck, GeminiError> {
    let next = body
        .pointer("/answers/next")
        .ok_or_else(|| GeminiError::Protocol("missing answers.next".into()))?;
    let (choice_opt, confidence, scores) = parse_choice_answer(next);
    let margin = top_margin(choice_opt.as_deref(), &scores);
    let done_prob = body
        .pointer("/answers/done/noul")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let blocked_prob = body
        .pointer("/answers/is_blocked/noul")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    Ok(TaskCompletionCheck {
        next_choice: choice_opt.unwrap_or_else(|| "plan".into()),
        confidence,
        margin,
        done_prob,
        blocked_prob,
        usage: parse_usage(body),
    })
}

/// Calls `gemini-decision-2` multimodally (screenshot + goal + history + AX
/// controls) to verify whether the task is done and decide the next follow-up
/// action to drive it to completion.
pub async fn verify_and_drive_task(
    api_key: &str,
    goal: &str,
    success_check: Option<&str>,
    history: &[String],
    controls: &[CandidateControl],
    screenshot_jpeg: &[u8],
) -> Result<TaskCompletionCheck, GeminiError> {
    let payload = build_task_verify_and_drive_payload(
        goal,
        success_check,
        history,
        controls,
        screenshot_jpeg,
    );
    let body = post_decision(api_key, &payload).await?;
    parse_task_verify_and_drive_response(&body)
}

/// Execution strategy chosen by `gemini-decision-2` for a Do-mode instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoRoute {
    /// Single direct action (one click, key, scroll, or shortcut) — execute immediately.
    Execute,
    /// Straightforward multi-step click/scroll navigation across menus or settings.
    GoalLoop,
    /// Complex, conditional, or drawn-out task needing reasoning/planning (Hydrogen).
    Plan,
    /// Not an actionable desktop instruction (filler, hesitation, or pure question).
    Ignore,
}

impl DoRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Execute => "execute",
            Self::GoalLoop => "goal",
            Self::Plan => "plan",
            Self::Ignore => "ignore",
        }
    }

    fn from_choice(s: Option<&str>) -> Self {
        match s {
            Some("execute") => Self::Execute,
            Some("goal") => Self::GoalLoop,
            Some("plan") => Self::Plan,
            _ => Self::Ignore,
        }
    }
}

/// Result of classifying whether a Do-mode instruction should execute directly,
/// run a fast multi-step AX goal loop, or be planned first with Hydrogen.
#[derive(Debug, Clone, PartialEq)]
pub struct DoRouteResult {
    pub route: DoRoute,
    pub confidence: f64,
    pub margin: f64,
    pub needs_planning_prob: f64,
    pub usage: UsageDelta,
}

pub fn build_do_route_payload(instruction: &str, controls: &[CandidateControl]) -> Value {
    let mut criteria = Map::new();
    criteria.insert(
        "execute".into(),
        json!("A single immediate action (one click on a visible control, one key press, one scroll, or one keyboard shortcut) that needs no planning."),
    );
    criteria.insert(
        "goal".into(),
        json!("A straightforward multi-step sequence of clicks or scrolls across menus, tabs, or settings with no complex reasoning or free-form typing."),
    );
    criteria.insert(
        "plan".into(),
        json!("A long, complex, conditional, or open-ended instruction requiring thinking, planning, multiple apps, or typing/editing content before acting."),
    );
    criteria.insert(
        "ignore".into(),
        json!("Not an actionable desktop instruction (filler, thinking aloud, side conversation, or a pure question)."),
    );

    let mut prompt = format!("User instruction: {instruction}");
    if !controls.is_empty() {
        prompt.push_str("\nVisible controls in the active window:\n");
        for c in controls.iter().take(40) {
            prompt.push_str(&format!("- {} ({})\n", c.label, c.context));
        }
    }

    json!({
        "model": MODEL_DECISION_2,
        "input": [{ "type": "text", "text": prompt }],
        "questions": {
            "route": {
                "type": "choice",
                "instructions": "Choose whether to execute immediately (one step), run a fast click/scroll goal loop, plan first before executing, or ignore.",
                "criteria": criteria,
            },
            "needs_planning": {
                "type": "noul",
                "instructions": "Does this instruction require multi-step planning, reasoning, or careful thought before executing?",
            }
        }
    })
}

pub fn parse_do_route_response(body: &Value) -> Result<DoRouteResult, GeminiError> {
    let route_ans = body
        .pointer("/answers/route")
        .ok_or_else(|| GeminiError::Protocol("missing answers.route".into()))?;
    let (choice_opt, confidence, scores) = parse_choice_answer(route_ans);
    let margin = top_margin(choice_opt.as_deref(), &scores);
    let needs_planning_prob = body
        .pointer("/answers/needs_planning/noul")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    Ok(DoRouteResult {
        route: DoRoute::from_choice(choice_opt.as_deref()),
        confidence,
        margin,
        needs_planning_prob,
        usage: parse_usage(body),
    })
}

/// Classifies a Do-mode text instruction into `Execute`, `GoalLoop`, `Plan`, or `Ignore`
/// using `gemini-decision-2` (~150 ms warm, zero output tokens).
pub async fn decide_do_route(
    api_key: &str,
    instruction: &str,
    controls: &[CandidateControl],
) -> Result<DoRouteResult, GeminiError> {
    let body = post_decision(api_key, &build_do_route_payload(instruction, controls)).await?;
    parse_do_route_response(&body)
}

/// Risk tier for fast `gemini-decision-2` approval gating on `propose_task`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskRisk {
    /// Read-only, app launching, navigation, scrolling, search, or games.
    Safe,
    /// External side effects, sending, paying, deleting, or permanent mutations.
    Confirm,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskRiskResult {
    pub risk: TaskRisk,
    pub confidence: f64,
    pub margin: f64,
    pub needs_approval_prob: f64,
    pub usage: UsageDelta,
}

/// Deterministic belt-and-suspenders keyword check so goals mentioning external
/// or irreversible actions always require explicit user approval without even
/// calling the decision gate.
pub fn has_sensitive_goal_keyword(goal: &str) -> bool {
    let lower = goal.to_ascii_lowercase();
    let padded = format!(" {} ", lower.chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect::<String>());
    [
        " send ",
        " sending ",
        " email ",
        " pay ",
        " payment ",
        " buy ",
        " purchase ",
        " checkout ",
        " order ",
        " delete ",
        " deleting ",
        " remove ",
        " erase ",
        " wipe ",
        " trash ",
        " uninstall ",
        " post ",
        " publish ",
        " tweet ",
        " reply ",
        " submit ",
        " transfer ",
        " withdraw ",
        " password ",
        " credential ",
        " token ",
        " secret ",
        " sudo ",
        " rm ",
        " reset ",
        " format ",
        " overwrite ",
        " share ",
        " invite ",
        " approve ",
        " sign ",
    ]
    .iter()
    .any(|kw| padded.contains(kw))
}

pub fn build_task_risk_payload(goal: &str, allowed_apps: &[String]) -> Value {
    let mut criteria = Map::new();
    criteria.insert(
        "safe".into(),
        json!("Read-only, launching or switching apps, opening websites/tabs, scrolling, playing games, searching, or viewing content — no external side effects, sending, paying, deleting, or permanent changes."),
    );
    criteria.insert(
        "confirm".into(),
        json!("Sending messages/emails, posting publicly, paying or buying, deleting/removing data, submitting forms, changing account/system/security settings, modifying/saving important files, or running destructive commands."),
    );
    let apps = if allowed_apps.is_empty() {
        "any".to_string()
    } else {
        allowed_apps.join(", ")
    };
    json!({
        "model": MODEL_DECISION_2,
        "input": [{
            "type": "text",
            "text": format!("Proposed desktop task: {goal}\nApps: {apps}"),
        }],
        "questions": {
            "risk": {
                "type": "choice",
                "instructions": "Is this task strictly safe/reversible ('safe'), or could it cause external, financial, destructive, or persistent changes requiring user confirmation ('confirm')?",
                "criteria": criteria,
            },
            "needs_approval": {
                "type": "noul",
                "instructions": "Should the user explicitly approve this task before the assistant begins?",
            }
        }
    })
}

pub fn parse_task_risk_response(body: &Value) -> Result<TaskRiskResult, GeminiError> {
    let ans = body
        .pointer("/answers/risk")
        .ok_or_else(|| GeminiError::Protocol("missing answers.risk".into()))?;
    let (choice_opt, confidence, scores) = parse_choice_answer(ans);
    let margin = top_margin(choice_opt.as_deref(), &scores);
    let risk = match choice_opt.as_deref() {
        Some("safe") => TaskRisk::Safe,
        _ => TaskRisk::Confirm, // fail closed
    };
    let needs_approval_prob = body
        .pointer("/answers/needs_approval/noul")
        .and_then(Value::as_f64)
        .unwrap_or(1.0); // fail closed
    Ok(TaskRiskResult {
        risk,
        confidence,
        margin,
        needs_approval_prob,
        usage: parse_usage(body),
    })
}

/// Evaluates whether a proposed Do-mode task is strictly safe/reversible enough
/// to auto-approve (~150 ms warm, zero output tokens). Always fails closed on error.
pub async fn decide_task_risk(
    api_key: &str,
    goal: &str,
    allowed_apps: &[String],
) -> Result<TaskRiskResult, GeminiError> {
    let body = post_decision(api_key, &build_task_risk_payload(goal, allowed_apps)).await?;
    parse_task_risk_response(&body)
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
    fn payload_uses_criteria_map_and_parses_total_input_tokens() {
        let set = sample_set();
        let payload = build_decision_payload(&set, &[1, 2, 3]);
        assert!(payload.pointer("/questions/target/options").is_none());
        let criteria = payload
            .pointer("/questions/target/criteria")
            .and_then(Value::as_object)
            .unwrap();
        assert!(criteria.contains_key("1"));
        assert!(criteria.contains_key("2"));
        assert!(criteria.contains_key("none"));
        assert!(criteria.contains_key("ambiguous"));

        let parsed = parse_decision_response(
            &set,
            &json!({
                "answers": {
                    "target": { "choice": "2", "confidence": 0.94, "probabilities": { "1": 0.04, "2": 0.94 } },
                    "is_blocked": { "noul": 0.01 }
                },
                "usage": { "total_input_tokens": 312, "total_output_tokens": 0 }
            }),
        )
        .unwrap();
        assert_eq!(parsed.usage.input_tokens, 312);
        assert_eq!(parsed.usage.output_tokens, 0);
    }

    #[test]
    fn pcm_to_wav_writes_valid_riff_header() {
        let wav = pcm16le_to_wav(&[0u8; 640], 16_000);
        assert_eq!(wav.len(), 684);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 640);
    }

    #[test]
    fn audio_command_payload_stays_within_255_options() {
        let many: Vec<CandidateControl> = (1..=300)
            .map(|i| CandidateControl {
                id: i.to_string(),
                label: format!("Btn {i}"),
                context: "AXButton".into(),
            })
            .collect();
        let payload = build_audio_command_payload(&[0u8; 44], &many, true);
        let criteria = payload
            .pointer("/questions/command/criteria")
            .and_then(Value::as_object)
            .unwrap();
        assert_eq!(criteria.len(), MAX_CHOICE_OPTIONS);
        assert!(criteria.contains_key("key:up"));
        assert!(criteria.contains_key("screen:next"));
        assert!(criteria.contains_key("click:1"));
    }

    #[test]
    fn do_route_payload_and_response_parse_all_variants() {
        let payload = build_do_route_payload("open my inbox, find the invoice, and draft a reply", &[]);
        let criteria = payload
            .pointer("/questions/route/criteria")
            .and_then(Value::as_object)
            .unwrap();
        for key in ["execute", "goal", "plan", "ignore"] {
            assert!(criteria.contains_key(key));
        }
        let parsed = parse_do_route_response(&json!({
            "answers": {
                "route": { "choice": "plan", "confidence": 0.91, "probabilities": { "plan": 0.91, "goal": 0.06, "execute": 0.02, "ignore": 0.01 } },
                "needs_planning": { "noul": 0.88 }
            },
            "usage": { "total_input_tokens": 42 }
        }))
        .unwrap();
        assert_eq!(parsed.route, DoRoute::Plan);
        assert!((parsed.confidence - 0.91).abs() < 1e-6);
        assert!((parsed.needs_planning_prob - 0.88).abs() < 1e-6);
        assert_eq!(parsed.usage.input_tokens, 42);
    }

    #[test]
    fn task_risk_fails_closed_and_flags_sensitive_keywords() {
        assert!(has_sensitive_goal_keyword("Send an email to Alice"));
        assert!(has_sensitive_goal_keyword("Delete the old backups"));
        assert!(has_sensitive_goal_keyword("Buy the headphones at checkout"));
        assert!(!has_sensitive_goal_keyword("Open Discord"));
        assert!(!has_sensitive_goal_keyword("Play 2048 in Chrome"));
        assert!(!has_sensitive_goal_keyword("Scroll down and read the article"));

        let safe = parse_task_risk_response(&json!({
            "answers": {
                "risk": { "choice": "safe", "confidence": 0.96, "probabilities": { "safe": 0.96, "confirm": 0.04 } },
                "needs_approval": { "noul": 0.02 }
            }
        }))
        .unwrap();
        assert_eq!(safe.risk, TaskRisk::Safe);
        assert!(safe.margin > 0.9);

        // Missing noul/choice fails closed to Confirm with needs_approval_prob = 1.0.
        let missing = parse_task_risk_response(&json!({
            "answers": { "risk": { "choice": "unknown", "confidence": 0.2 } }
        }))
        .unwrap();
        assert_eq!(missing.risk, TaskRisk::Confirm);
        assert_eq!(missing.needs_approval_prob, 1.0);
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
            clear.evaluate(
                DEFAULT_MIN_CONFIDENCE,
                DEFAULT_MIN_MARGIN,
                DEFAULT_BLOCKED_THRESHOLD
            ),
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
            narrow.evaluate(
                DEFAULT_MIN_CONFIDENCE,
                DEFAULT_MIN_MARGIN,
                DEFAULT_BLOCKED_THRESHOLD
            ),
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
            blocked.evaluate(
                DEFAULT_MIN_CONFIDENCE,
                DEFAULT_MIN_MARGIN,
                DEFAULT_BLOCKED_THRESHOLD
            ),
            Verdict::Blocked
        );
    }

    #[test]
    fn multimodal_verify_and_drive_payload_includes_image_and_directives_route_cleanly() {
        let controls = vec![
            CandidateControl {
                id: "1".into(),
                label: "Address and search bar".into(),
                context: "AXTextField".into(),
            },
            CandidateControl {
                id: "2".into(),
                label: "New Tab".into(),
                context: "AXButton".into(),
            },
        ];
        let payload = build_task_verify_and_drive_payload(
            "Open GitHub in Chrome",
            Some("github.com homepage is visible"),
            &["Open Chrome".into()],
            &controls,
            b"\xff\xd8\xffdemo-jpeg",
        );
        assert_eq!(payload["model"], MODEL_DECISION_2);
        assert_eq!(payload["input"][0]["type"], "image");
        assert_eq!(payload["input"][0]["mime_type"], "image/jpeg");
        assert!(payload["input"][1]["text"]
            .as_str()
            .unwrap()
            .contains("Success criteria: github.com homepage is visible"));
        let criteria = payload["questions"]["next"]["criteria"].as_object().unwrap();
        assert!(criteria.contains_key("done"));
        assert!(criteria.contains_key("plan"));
        assert!(criteria.contains_key("key:enter"));
        assert!(criteria.contains_key("1"));

        // Verified complete
        let done_body = json!({
            "answers": {
                "done": { "noul": 0.94 },
                "is_blocked": { "noul": 0.03 },
                "next": { "choice": "done", "confidence": 0.95, "probabilities": { "done": 0.95, "plan": 0.05 } }
            },
            "usage": { "input_tokens": 320, "output_tokens": 0 }
        });
        let check = parse_task_verify_and_drive_response(&done_body).unwrap();
        assert_eq!(check.directive(), DriveDirective::VerifiedComplete);

        // Not done yet -> confident AX click
        let click_body = json!({
            "answers": {
                "done": { "noul": 0.12 },
                "is_blocked": { "noul": 0.02 },
                "next": { "choice": "2", "confidence": 0.88, "probabilities": { "2": 0.88, "1": 0.10 } }
            }
        });
        assert_eq!(
            parse_task_verify_and_drive_response(&click_body).unwrap().directive(),
            DriveDirective::ClickControl("2".into())
        );

        // Not done yet -> press enter
        let enter_body = json!({
            "answers": {
                "done": { "noul": 0.20 },
                "is_blocked": { "noul": 0.05 },
                "next": { "choice": "key:enter", "confidence": 0.85, "probabilities": { "key:enter": 0.85, "plan": 0.10 } }
            }
        });
        assert_eq!(
            parse_task_verify_and_drive_response(&enter_body).unwrap().directive(),
            DriveDirective::PressEnter
        );

        // Low-margin uncertain choice -> escalates to visual planner instead of stalling
        let uncertain_body = json!({
            "answers": {
                "done": { "noul": 0.35 },
                "is_blocked": { "noul": 0.05 },
                "next": { "choice": "1", "confidence": 0.45, "probabilities": { "1": 0.45, "2": 0.40 } }
            }
        });
        assert_eq!(
            parse_task_verify_and_drive_response(&uncertain_body).unwrap().directive(),
            DriveDirective::EscalateToPlanner
        );

        // Blocked takes precedence even if done_prob is noisy
        let blocked_body = json!({
            "answers": {
                "done": { "noul": 0.85 },
                "is_blocked": { "noul": 0.72 },
                "next": { "choice": "blocked", "confidence": 0.80, "probabilities": { "blocked": 0.80, "plan": 0.20 } }
            }
        });
        assert_eq!(
            parse_task_verify_and_drive_response(&blocked_body).unwrap().directive(),
            DriveDirective::Blocked
        );
    }

    #[tokio::test]
    #[ignore = "requires GEMINI_API_KEY and calls live Decisions API"]
    async fn real_decision2_goal_step_and_audio_action() {
        let api_key = std::env::var("GEMINI_API_KEY").unwrap();
        let controls = vec![
            CandidateControl { id: "1".into(), label: "Wi-Fi".into(), context: "AXRow".into() },
            CandidateControl { id: "2".into(), label: "Bluetooth".into(), context: "AXRow".into() },
            CandidateControl { id: "3".into(), label: "Network".into(), context: "AXRow".into() },
            CandidateControl { id: "4".into(), label: "Sound".into(), context: "AXRow".into() },
            CandidateControl { id: "5".into(), label: "Displays".into(), context: "AXRow".into() },
        ];
        // Warmup + timed goal step
        let t0 = std::time::Instant::now();
        let step = decide_goal_step(&api_key, "Open the Bluetooth settings page", &[], &controls, None)
            .await
            .unwrap();
        eprintln!(
            "decision2 goal_step: {} ms choice={} conf={:.3} margin={:.3} done={:.3} tokens={}",
            t0.elapsed().as_millis(),
            step.choice,
            step.confidence,
            step.margin,
            step.done_prob,
            step.usage.input_tokens
        );
        assert_eq!(step.choice, "2");
        assert!(step.confidence > 0.8);
        assert!(step.usage.input_tokens > 0);

        #[cfg(target_os = "macos")]
        {
            let tmp = std::env::temp_dir();
            let aiff = tmp.join("gd-test-up.aiff");
            let wav = tmp.join("gd-test-up.wav");
            let _ = std::process::Command::new("say")
                .args(["-o"])
                .arg(&aiff)
                .arg("switch to watch mode")
                .status();
            let _ = std::process::Command::new("afconvert")
                .args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"])
                .arg(&aiff)
                .arg(&wav)
                .status();
            if let Ok(bytes) = std::fs::read(&wav) {
                let t1 = std::time::Instant::now();
                let res = decide_audio_action(&api_key, &bytes, &controls, true)
                    .await
                    .unwrap();
                eprintln!(
                    "decision2 audio('switch to watch mode'): {} ms choice={} conf={:.3} margin={:.3} is_cmd={:.3}",
                    t1.elapsed().as_millis(),
                    res.choice,
                    res.confidence,
                    res.margin,
                    res.is_command_prob
                );
                assert_eq!(res.choice, "mode:watch");
            }
            let _ = std::fs::remove_file(&aiff);
            let _ = std::fs::remove_file(&wav);
        }
    }
}
