mod targeting;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Window (ms) in which a duplicate `request_step` emitted by Gemini Live for
/// an already-executed local fast-path action is acknowledged without re-firing.
const LOCAL_DEDUP_TTL_MS: u64 = 2_500;

type RecentLocalActions = Arc<Mutex<VecDeque<(String, Instant)>>>;

fn record_local_action(recent: &RecentLocalActions, fingerprint: String) {
    let now = Instant::now();
    if let Ok(mut guard) = recent.lock() {
        while guard.front().is_some_and(|(_, exp)| *exp <= now) {
            guard.pop_front();
        }
        if guard.len() >= 8 {
            guard.pop_front();
        }
        guard.push_back((fingerprint, now + Duration::from_millis(LOCAL_DEDUP_TTL_MS)));
    }
}

fn consume_recent_local_action(recent: &RecentLocalActions, fingerprint: &str) -> bool {
    let now = Instant::now();
    let Ok(mut guard) = recent.lock() else {
        return false;
    };
    guard.retain(|(_, exp)| *exp > now);
    if let Some(pos) = guard.iter().position(|(fp, _)| fp == fingerprint) {
        guard.remove(pos);
        true
    } else {
        false
    }
}

#[derive(Debug, PartialEq)]
enum Executor {
    Decision,
    Live,
    LocalApp,
}

// Route classification races Live. The first executor to claim this
// utterance owns all of its steps, independent of network latency.
fn live_owns(owner: &OnceLock<Executor>) -> bool {
    *owner.get_or_init(|| Executor::Live) == Executor::Live
}

// One owner per spoken command. A Live response may contain several
// function calls, including batches, for the same locally handled gesture.
#[derive(Default, PartialEq, Debug)]
enum VoiceTurn {
    #[default]
    General,
    Click,
    Button(String),
    Navigation,
    Back,
    Local,
    Preview,
    Image {
        scroll: bool,
    },
}

impl VoiceTurn {
    fn next(&self, text: &str) -> Self {
        let lower = text.trim().to_lowercase();
        if matches!(self, Self::Image { .. })
            && matches!(
                lower.trim_end_matches(['.', '!', '?']),
                "click it" | "open it" | "click on it" | "open it again" | "click that"
            )
        {
            return Self::Image { scroll: false };
        }
        // A selection inside an image has no actionable control. Point at
        // the subject until the user explicitly asks for a click.
        if matches!(self, Self::Image { .. })
            && lower.starts_with("select ")
            && !["button", "menu", "tab", "text", "all", "file"]
                .iter()
                .any(|word| {
                    lower
                        .split_whitespace()
                        .any(|w| w.trim_end_matches('.') == *word)
                })
        {
            return Self::Preview;
        }
        Self::from_text(text)
    }

    fn from_text(text: &str) -> Self {
        let lower = text.to_lowercase();
        let words: Vec<_> = lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        if (words.contains(&"highlight")
            && !words
                .iter()
                .any(|w| matches!(*w, "text" | "paragraph" | "sentence" | "cells" | "row")))
            || lower.contains("point out")
            || lower.contains("point at")
        {
            return Self::Preview;
        }
        if words
            .iter()
            .any(|w| matches!(*w, "image" | "picture" | "painting" | "photo" | "artwork"))
            && words
                .iter()
                .any(|w| matches!(*w, "click" | "tap" | "open" | "select" | "no"))
        {
            return Self::Image {
                scroll: words.contains(&"scroll"),
            };
        }
        if words.ends_with(&["go", "back"]) || words == ["back"] {
            if let Some(LocalCommand::Action {
                action: ActionKind::KeyChord { key, .. },
                ..
            }) = gemdive_core::parse_local_command(text)
            {
                if key == "[" {
                    return Self::Back;
                }
            }
        }
        // Keep explicit sequences on the planner. Single gestures never
        // race the goal loop, even if described with a long sentence.
        if !words
            .iter()
            .any(|w| matches!(*w, "and" | "then" | "after" | "before"))
        {
            let command = lower.trim_matches(|c: char| !c.is_alphanumeric());
            let command = command.strip_prefix("please ").unwrap_or(command);
            if ["go to ", "navigate to ", "take me to "]
                .iter()
                .any(|prefix| command.starts_with(prefix))
            {
                return Self::Navigation;
            }
            if matches!(
                command,
                "start a new game"
                    | "start new game"
                    | "new game"
                    | "click new game"
                    | "click on new game"
                    | "click the new game"
            ) {
                return Self::Button("new game".into());
            }
            if words.contains(&"click")
                && !words
                    .iter()
                    .any(|w| matches!(*w, "double" | "twice" | "scroll"))
                && !lower.contains("right click")
            {
                if command.ends_with(" button") {
                    if let Some(label) = gemdive_input::extract_target_label(command) {
                        return Self::Button(label);
                    }
                }
                return Self::Click;
            }
        }
        Self::General
    }

    fn guard(&self, name: &str) -> Option<Value> {
        if !is_execution_tool(name) {
            return None;
        }
        match self {
            Self::Local => Some(json!({"ok":true,"silent":true,"deduplicated":true,
                "instruction":"Already handled locally. Wait for the next spoken command."})),
            Self::Preview => Some(
                json!({"ok":false,"error":"Highlight with preview_target only. Do not click."}),
            ),
            Self::Image { .. } if !matches!(name, "request_step" | "propose_task") => Some(
                json!({"ok":false,"error":"Use request_step at the image center. Inspect if needed. Scroll separately if requested."}),
            ),
            _ => None,
        }
    }
}

fn is_execution_tool(name: &str) -> bool {
    matches!(
        name,
        "request_step"
            | "execute_batch"
            | "click_element"
            | "run_goal"
            | "run_skill"
            | "open_url"
            | "open_app"
            | "propose_task"
            | "finish_task"
            | "run_command"
            | "invoke_mcp_tool"
            | "clipboard"
    ) || name.starts_with("mcp__")
}

#[derive(Default)]
struct Inspection {
    // Replaced on every utterance so late crops cannot authorize a new turn.
    target: Mutex<Option<(String, Rect)>>,
}

impl Inspection {
    fn bounds(&self, id: &str) -> Option<Rect> {
        let guard = self.target.lock().ok()?;
        let (key, rect) = guard.as_ref()?;
        (key == id).then_some(*rect)
    }

    fn covers(&self, id: &str, at: Point) -> bool {
        self.bounds(id).is_some_and(|r| r.contains(at))
    }
}

fn try_dispatch_fast_do_action(
    app: &AppHandle,
    handle: &TaskHandle,
    recent: &RecentLocalActions,
    telemetry: &TelemetryLog,
    cmd: LocalCommand,
) -> bool {
    let LocalCommand::Action {
        label,
        action,
        effect,
    } = cmd
    else {
        return false;
    };
    if effect.requires_consent() {
        return false;
    }
    let snap = handle.snapshot();
    let Some(brief) = snap.active_brief.as_ref().filter(|_| {
        !snap.standby
            && snap.mode == Mode::Do
            && snap.phase == TaskPhase::Running
            && snap.gate_open
            && snap.pending_consent.is_none()
            && snap.permissions.accessibility
    }) else {
        return false;
    };
    let fp = gemdive_core::local_cmd::action_fingerprint(&action);
    record_local_action(recent, fp.clone());
    static FAST_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = FAST_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = now_ms();
    handle.send(Event::SubmitProposal {
        proposal: Proposal {
            task_id: brief.task_id.clone(),
            revision: snap.revision,
            epoch: snap.epoch,
            step_id: format!("fast-{ts}-{seq}"),
            observation_id: format!("fast-obs-{ts}-{seq}"),
            label: label.clone(),
            target: None,
            action,
            effect,
            expected_result: label.clone(),
        },
        now_ms: ts,
        target_context: "Fast local path".into(),
    });
    let detail = fp;
    telemetry.record(
        "local_cmd",
        format!("Fast: {label}"),
        Some(0),
        true,
        Some(detail),
    );
    let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
    true
}

use gemdive_audio::{silence_chunk_100ms, start_gated_streams, PlaybackQueue};
use gemdive_capture::{
    capture_display, display_bounds, list_displays, resolve_display, DisplayInfo, FrameCache,
    LiveFrameGate, LIVE_STREAM_INTERVAL_MS,
};
use gemdive_core::{
    ActionKind, EffectKind, Event, InterruptReason, LocalCommand, MemoryStore, Mode, Point,
    Proposal, Rect, TaskBrief, TaskHandle, TaskPhase, UsageEntry,
};
use gemdive_gemini::live::{
    LiveConfig, LiveInbound, LiveModel, LiveOutbound, LiveSession, DEFAULT_SYSTEM_INSTRUCTION,
};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::telemetry::TelemetryLog;
use crate::TELEMETRY_EVENT;

#[derive(Debug, Clone)]
pub struct VoicePrefs {
    pub voice: String,
    pub language: String,
    pub thinking_level: String,
    pub system_prompt_extra: String,
    pub greet_on_connect: bool,
}

impl Default for VoicePrefs {
    fn default() -> Self {
        Self {
            voice: "Fola".into(),
            language: "en-US".into(),
            thinking_level: "minimal".into(),
            system_prompt_extra: String::new(),
            greet_on_connect: true,
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[derive(Debug, Clone, Default)]
pub struct LiveStatus {
    pub connected: bool,
    pub connecting: bool,
    pub model: Option<String>,
    pub error: Option<String>,
}

/// Manages the active Gemini Live session (Duplex 1 or Live 1), 1 FPS capture
/// feeder, and CoreAudio capture/playback worker thread.
#[derive(Clone)]
pub struct LiveRuntime {
    pub(crate) transmit: Arc<AtomicBool>,
    app: AppHandle,
    playback: PlaybackQueue,
    frames: Arc<Mutex<FrameCache>>,
    /// Active captured display ID (`0` = primary/main display).
    active_display_id: Arc<AtomicU32>,
    /// Lock-free flag mirrored from `inner.active.is_some()` for `CaptureWorker`.
    connected: Arc<AtomicBool>,
    /// Hard-mutes model audio playback and `Gem:` captions whenever in Do mode.
    /// Set synchronously on local/tool mode switches to close the async reducer gap.
    do_mode_silent: Arc<AtomicBool>,
    typed_turn: Arc<Mutex<Option<String>>>,
    input_generation: Arc<AtomicU64>,
    /// Recently dispatched local fast-path actions awaiting dedup against Live tool calls.
    recent_local_actions: RecentLocalActions,
    memory: MemoryStore,
    telemetry: Arc<TelemetryLog>,
    voice_prefs: Arc<Mutex<VoicePrefs>>,
    inner: Arc<Mutex<SessionSlot>>,
}

// A reservation spans the HTTP request, socket handshake and active workers.
// Replacing it invalidates all three, including work queued but not yet polled.
#[derive(Default)]
struct SessionSlot {
    active: Option<ActiveSession>,
    owner: Option<CancellationToken>,
    error: Option<String>,
}

impl SessionSlot {
    fn invalidate(&mut self) -> Option<ActiveSession> {
        if let Some(owner) = self.owner.take() {
            owner.cancel();
        }
        self.active.take()
    }

    fn reserve(&mut self) -> CancellationToken {
        debug_assert!(self.owner.is_none());
        self.error = None;
        self.owner.insert(CancellationToken::new()).clone()
    }
}

enum SessionKind {
    Live(LiveSession),
    Decision2,
}

struct ActiveSession {
    kind: SessionKind,
    started_at_ms: u64,
    audio_stop: Option<std::sync::mpsc::SyncSender<()>>,
}

impl LiveRuntime {
    pub fn new(app: AppHandle, memory: MemoryStore, telemetry: Arc<TelemetryLog>) -> Self {
        Self {
            app,
            transmit: Arc::new(AtomicBool::new(true)),
            playback: PlaybackQueue::new(),
            frames: Arc::new(Mutex::new(FrameCache::new())),
            active_display_id: Arc::new(AtomicU32::new(0)),
            connected: Arc::new(AtomicBool::new(false)),
            do_mode_silent: Arc::new(AtomicBool::new(false)),
            typed_turn: Arc::default(),
            input_generation: Arc::default(),
            recent_local_actions: Arc::new(Mutex::new(VecDeque::with_capacity(8))),
            memory,
            telemetry,
            voice_prefs: Arc::new(Mutex::new(VoicePrefs::default())),
            inner: Arc::default(),
        }
    }

    pub fn set_audio_output(&self, enabled: bool, volume: f32) {
        self.playback.set_muted(!enabled);
        self.playback.set_volume(volume);
    }

    pub fn set_do_mode_silent(&self, silent: bool) {
        let prev = self.do_mode_silent.swap(silent, Ordering::AcqRel);
        if silent && !prev {
            self.flush_audio();
        }
    }

    fn is_do_silent(&self, handle: &TaskHandle) -> bool {
        self.do_mode_silent.load(Ordering::Acquire) || handle.snapshot().mode == Mode::Do
    }

    pub fn set_voice_prefs(&self, prefs: VoicePrefs) {
        *self.voice_prefs.lock().unwrap_or_else(|e| e.into_inner()) = prefs;
    }

    fn emit_telemetry(&self) {
        let _ = self.app.emit(TELEMETRY_EVENT, &self.telemetry.snapshot());
    }

    pub fn status(&self) -> LiveStatus {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let error = guard.error.clone();
        let connecting = guard.owner.is_some();
        match guard.active.as_ref() {
            Some(active) => LiveStatus {
                connected: true,
                connecting: false,
                model: Some(match &active.kind {
                    SessionKind::Live(s) => s.model().as_str().to_string(),
                    SessionKind::Decision2 => gemdive_gemini::MODEL_DECISION_2.to_string(),
                }),
                error: None,
            },
            None => LiveStatus {
                connected: false,
                connecting,
                model: None,
                error,
            },
        }
    }

    pub fn flush_audio(&self) {
        self.playback.flush();
        self.playback.set_ducked(false);
    }

    pub fn frames(&self) -> Arc<Mutex<FrameCache>> {
        Arc::clone(&self.frames)
    }

    pub fn active_display_id(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.active_display_id)
    }

    pub fn active_display_option(&self) -> Option<u32> {
        match self.active_display_id.load(Ordering::Acquire) {
            0 => None,
            id => Some(id),
        }
    }

    pub fn set_active_display(&self, display_id: u32) {
        self.active_display_id.store(display_id, Ordering::Release);
    }

    pub fn is_connected_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.connected)
    }

    pub fn stop(&self) {
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.clear(&mut slot);
    }

    fn clear(&self, slot: &mut SessionSlot) {
        self.connected.store(false, Ordering::Release);
        self.typed_turn.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.recent_local_actions.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let prev = slot.invalidate();
        self.flush_audio();
        if let Some(active) = prev {
            if let SessionKind::Live(session) = &active.kind {
                session.close();
                self.record_elapsed(session, active.started_at_ms);
            }
            if let Some(tx) = active.audio_stop {
                let _ = tx.send(());
            }
        }
    }

    fn record_elapsed(&self, session: &LiveSession, started_at_ms: u64) {
        if session.model() != LiveModel::Duplex1 {
            return;
        }
        let now = now_ms();
        let secs = now.saturating_sub(started_at_ms) / 1_000;
        if secs > 0 {
            let _ = self.memory.record_usage(&UsageEntry {
                request_id: session.interaction_id().to_string(),
                model: session.model().as_str().to_string(),
                duplex_seconds: secs,
                input_tokens: 0,
                output_tokens: 0,
                recorded_at_ms: now,
            });
        }
    }

    pub fn reserve_idle(&self) -> Option<CancellationToken> {
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if slot.owner.is_some() {
            return None;
        }
        Some(slot.reserve())
    }

    fn finish(&self, owner: &CancellationToken, handle: &TaskHandle, error: Option<String>) {
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if owner.is_cancelled() {
            return;
        }
        self.clear(&mut slot);
        slot.error = error;
        handle.send(Event::EnterStandby);
        handle.send(Event::RefreshSnapshot);
    }

    pub async fn test_greeting(&self, cfg: LiveConfig, volume: f32) -> Result<(), String> {
        let owner = self
            .reserve_idle()
            .ok_or("End the active session before testing")?;
        let result = fetch_greeting(cfg, &owner).await;
        let playback_owner = owner.clone();
        let result = match result {
            Ok(pcm) if !owner.is_cancelled() => tokio::task::spawn_blocking(move || {
                gemdive_audio::play_greeting(&pcm, volume, || playback_owner.is_cancelled())
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r),
            Ok(_) => Err("Voice test cancelled".into()),
            Err(err) => Err(err),
        };
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !owner.is_cancelled() {
            slot.invalidate();
        }
        result
    }

    pub async fn connect(
        &self,
        model: LiveModel,
        api_key: String,
        handle: TaskHandle,
        owner: CancellationToken,
    ) -> Result<String, String> {
        self.connect_inner(model, api_key, handle, None, true, owner)
            .await
            .map(|session| session.interaction_id().to_string())
    }

    /// Starts a swappable **Gemini Decision 2** direct-audio session (no WebSocket,
    /// no ASR, zero output tokens, ~215 ms per command).
    pub fn connect_decision2(
        &self,
        api_key: String,
        handle: TaskHandle,
        owner: CancellationToken,
    ) -> Result<String, String> {
        if api_key.trim().is_empty() {
            return Err("Save your Gemini API key in Setup or set GEMINI_API_KEY".into());
        }
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if owner.is_cancelled() {
            return Err("Connection cancelled".into());
        }
        let started_at_ms = now_ms();
        let in_do = handle.snapshot().mode == Mode::Do;
        self.set_do_mode_silent(in_do);
        if !in_do {
            self.playback.push_chime(true);
        }
        let audio_stop = crate::decision_bridge::spawn_decision_audio_session(
            self.app.clone(),
            api_key,
            handle.clone(),
            self.playback.clone(),
            self.memory.clone(),
            Arc::clone(&self.telemetry),
            owner,
        );
        slot.active = Some(ActiveSession {
            kind: SessionKind::Decision2,
            started_at_ms,
            audio_stop: Some(audio_stop),
        });
        self.connected.store(true, Ordering::Release);
        self.telemetry.record(
            "live_connect",
            format!("Connected ({})", gemdive_gemini::MODEL_DECISION_2),
            Some(0),
            true,
            Some("direct-audio".into()),
        );
        self.emit_telemetry();
        handle.send(Event::RefreshSnapshot);
        Ok(format!("d2-{started_at_ms}"))
    }

    async fn connect_inner(
        &self,
        model: LiveModel,
        api_key: String,
        handle: TaskHandle,
        seed_context: Option<String>,
        allow_greeting: bool,
        cancel: CancellationToken,
    ) -> Result<LiveSession, String> {
        handle.send(Event::RefreshSnapshot);

        let prefs = self
            .voice_prefs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let in_do = handle.snapshot().mode == Mode::Do;
        self.set_do_mode_silent(in_do);
        let should_greet = prefs.greet_on_connect && allow_greeting && !in_do;
        let mut system_instruction = DEFAULT_SYSTEM_INSTRUCTION.to_string();
        let displays = list_displays();
        if displays.len() > 1 {
            let active = resolve_display(self.active_display_option());
            let rects: Vec<(u32, Rect)> = displays.iter().map(|d| (d.id, d.bounds)).collect();
            let app_map = gemdive_input::apps_for_display_rects(&rects);
            let summary: Vec<String> = displays
                .iter()
                .map(|d| {
                    let apps = app_map.get(&d.id).map(Vec::as_slice).unwrap_or(&[]);
                    if apps.is_empty() {
                        format!(
                            "{} ({}, {}x{})",
                            d.index,
                            d.position,
                            d.bounds.width.round() as i64,
                            d.bounds.height.round() as i64
                        )
                    } else {
                        format!(
                            "{} ({}, {}x{}, apps: {})",
                            d.index,
                            d.position,
                            d.bounds.width.round() as i64,
                            d.bounds.height.round() as i64,
                            apps.join(", ")
                        )
                    }
                })
                .collect();
            let active_idx = active.map_or(1, |d| d.index);
            system_instruction.push_str(&format!(
                " Attached displays: {}. Currently viewing display {active_idx}.",
                summary.join("; ")
            ));
        }
        if should_greet {
            system_instruction.push_str(" Immediately say only ‘Hi, I’m Gem.’ Then listen.");
        }
        if !prefs.system_prompt_extra.trim().is_empty() {
            system_instruction.push(' ');
            system_instruction.push_str(prefs.system_prompt_extra.trim());
        }
        // Inject bounded persistent workspace memories and saved reusable skills.
        let saved_memories = self.memory.list_memories(12).unwrap_or_default();
        let saved_skills = self.memory.list_skills(12).unwrap_or_default();
        if let Some(ctx) = gemdive_core::format_session_context(&saved_memories, &saved_skills) {
            system_instruction.push('\n');
            system_instruction.push_str(&ctx);
        }
        // Dynamically promote connected MCP server tools as first-class native Live tools.
        let external_tools: Vec<gemdive_gemini::live::ExternalTool> = self
            .app
            .state::<crate::AppState>()
            .mcp
            .list_tools()
            .await
            .into_iter()
            .map(|t| gemdive_gemini::live::ExternalTool {
                server: t.server,
                name: t.name,
                description: t.description,
                input_schema: t.input_schema,
            })
            .collect();

        let cfg = LiveConfig {
            model,
            api_key: api_key.clone(),
            system_instruction,
            voice: prefs.voice,
            language: prefs.language,
            thinking_level: Some(prefs.thinking_level),
            seed_context,
            external_tools,
        };
        let t0 = now_ms();
        self.telemetry.mark_turn_start();
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("Connection cancelled".into()),
            result = tokio::time::timeout(Duration::from_secs(25), LiveSession::connect(cfg)) =>
                result.map_err(|_| "Gemini Live connection timed out".to_string())
                    .and_then(|r| r.map_err(|e| e.to_string())),
        };
        let (session, inbound) = match result {
            Ok(pair) => {
                let dur = now_ms().saturating_sub(t0);
                self.telemetry.record(
                    "live_connect",
                    format!("Connected ({})", model.as_str()),
                    Some(dur),
                    true,
                    None,
                );
                self.emit_telemetry();
                pair
            }
            Err(e) => {
                let dur = now_ms().saturating_sub(t0);
                let msg = e.to_string();
                self.telemetry.record(
                    "live_connect",
                    format!("Connect failed ({})", model.as_str()),
                    Some(dur),
                    false,
                    Some(msg.clone()),
                );
                self.emit_telemetry();
                self.finish(&cancel, &handle, Some(msg.clone()));
                return Err(msg);
            }
        };
        {
            let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if cancel.is_cancelled() {
                session.close();
                return Err("Connection cancelled".into());
            }
            if handle.snapshot().mode != Mode::Do {
                self.playback.push_chime(true);
            }
            let started_at_ms = now_ms();
            let audio_stop = self.spawn_audio_thread(session.clone(), cancel.clone());
            self.spawn_capture_loop(handle.clone(), session.clone(), cancel.clone());
            slot.active = Some(ActiveSession {
                kind: SessionKind::Live(session.clone()),
                started_at_ms,
                audio_stop,
            });
            self.connected.store(true, Ordering::Release);
            self.spawn_inbound_loop(
                model,
                api_key,
                handle.clone(),
                session.clone(),
                started_at_ms,
                inbound,
                cancel,
            );
            handle.send(Event::RefreshSnapshot);
        }

        // Live 1 is turn-based and waits for a user turn before speaking.
        if model == LiveModel::Live1 && should_greet {
            let _ = session
                .send(LiveOutbound::TextTurn("Say only ‘Hi, I’m Gem.’".into()))
                .await;
        }
        Ok(session)
    }

    async fn reconnect_in_place(
        &self,
        model: LiveModel,
        api_key: String,
        interaction_id: String,
        handle: TaskHandle,
        previous: &CancellationToken,
    ) -> Result<(), String> {
        let (session, inbound) = tokio::select! {
            biased;
            _ = previous.cancelled() => return Err("Reconnect cancelled".into()),
            result = tokio::time::timeout(Duration::from_secs(20), LiveSession::reconnect(model, &api_key, interaction_id.clone())) =>
                result.map_err(|_| "Gemini Live reconnect timed out".to_string())?.map_err(|e| e.to_string())?,
        };
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if previous.is_cancelled() {
            session.close();
            return Err("Reconnect cancelled".into());
        }
        self.clear(&mut slot);
        let cancel = slot.reserve();
        let started_at_ms = now_ms();
        let audio_stop = self.spawn_audio_thread(session.clone(), cancel.clone());
        self.spawn_capture_loop(handle.clone(), session.clone(), cancel.clone());
        self.spawn_inbound_loop(
            model,
            api_key,
            handle,
            session.clone(),
            started_at_ms,
            inbound,
            cancel.clone(),
        );
        slot.active = Some(ActiveSession {
            kind: SessionKind::Live(session),
            started_at_ms,
            audio_stop,
        });
        self.connected.store(true, Ordering::Release);
        info!(%interaction_id, "Gemini Live session reconnected (grants remain revoked)");
        Ok(())
    }

    /// Sends a typed user instruction. On Duplex 1 (which does not support
    /// mid-session typed turns), hands off to a seeded Live 1 session without
    /// pausing the active task unless explicitly requested.
    pub async fn send_typed_turn(
        &self,
        text: String,
        api_key: String,
        handle: TaskHandle,
    ) -> Result<(), String> {
        enum TypedRoute {
            Live(LiveSession),
            Decision2(CancellationToken),
            Connect(CancellationToken, bool),
        }
        let route = {
            let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match slot.active.as_ref() {
                Some(a) if matches!(&a.kind, SessionKind::Decision2) => {
                    TypedRoute::Decision2(slot.owner.clone().unwrap_or_default())
                }
                Some(a) => match &a.kind {
                    SessionKind::Live(s) if s.model() == LiveModel::Live1 => {
                        TypedRoute::Live(s.clone())
                    }
                    _ => {
                        self.clear(&mut slot);
                        let owner = slot.reserve();
                        handle.send(Event::Wake);
                        TypedRoute::Connect(owner, true)
                    }
                },
                None => {
                    self.clear(&mut slot);
                    let owner = slot.reserve();
                    handle.send(Event::Wake);
                    TypedRoute::Connect(owner, false)
                }
            }
        };
        if let TypedRoute::Decision2(cancel) = route {
            handle.send(Event::SetTranscript(Some(format!("You: {text}"))));
            let outcome = crate::decision_bridge::route_and_execute_do_prompt(
                &self.app,
                &api_key,
                &handle,
                &self.memory,
                &self.telemetry,
                &text,
                true,
                || true,
                &cancel,
            )
            .await;
            let summary = match outcome {
                crate::decision_bridge::DoRouteOutcome::Planned(r) => Some(format!(
                    "{} of {} acknowledged · {} failed",
                    r.acknowledged, r.submitted, r.failed
                )),
                crate::decision_bridge::DoRouteOutcome::Blocked(reason) => return Err(reason),
                crate::decision_bridge::DoRouteOutcome::GoalLoop(res) => {
                    let status = res.get("status").and_then(Value::as_str).unwrap_or("done");
                    let steps = res.get("steps_taken").and_then(Value::as_u64).unwrap_or(0);
                    Some(format!("Decision 2: {status} ({steps} steps)"))
                }
                crate::decision_bridge::DoRouteOutcome::PassThrough => {
                    let res = crate::decision_bridge::run_decision_goal_loop(
                        &self.app,
                        &api_key,
                        &handle,
                        &self.memory,
                        &self.telemetry,
                        &text,
                        8,
                        &cancel,
                    )
                    .await;
                    let status = res.get("status").and_then(Value::as_str).unwrap_or("done");
                    let steps = res.get("steps_taken").and_then(Value::as_u64).unwrap_or(0);
                    Some(format!("Decision 2: {status} ({steps} steps)"))
                }
                crate::decision_bridge::DoRouteOutcome::Ignored => None,
            };
            if let Some(msg) = summary {
                handle.send(Event::SetTranscript(Some(msg)));
            }
            return Ok(());
        }
        let existing = match route {
            TypedRoute::Live(s) => Ok(s),
            TypedRoute::Connect(owner, handoff) => Err((owner, handoff)),
            TypedRoute::Decision2(_) => unreachable!(),
        };
        let session = match existing {
            Ok(session) => session,
            Err((owner, handoff)) => {
                let snap = handle.snapshot();
                let seed = handoff.then(|| format!(
                    "Handoff from Duplex 1 (mode={:?}, phase={:?}, rev={}, completed_steps={}). Continue assisting the user with their next typed message.",
                    snap.mode, snap.phase, snap.revision, snap.completed_steps
                ));
                self.connect_inner(LiveModel::Live1, api_key, handle, seed, false, owner)
                    .await?
            }
        };
        self.telemetry.mark_turn_start();
        self.input_generation.fetch_add(1, Ordering::AcqRel);
        *self.typed_turn.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.clone());
        session
            .send(LiveOutbound::TextTurn(text))
            .await
            .map_err(|e| e.to_string())
    }

    fn spawn_audio_thread(
        &self,
        session: LiveSession,
        cancel: CancellationToken,
    ) -> Option<std::sync::mpsc::SyncSender<()>> {
        let (mic_tx, mut mic_rx) = mpsc::channel::<Vec<u8>>(64);
        let (stop_tx, stop_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let playback = self.playback.clone();
        let audio_rt = self.clone();
        let stream_cancel = cancel.clone();

        let _ = std::thread::Builder::new()
            .name("gemdive-audio".into())
            .spawn(move || {
                while !stream_cancel.is_cancelled() {
                    let streams = start_gated_streams(
                        mic_tx.clone(),
                        playback.clone(),
                        audio_rt.transmit.clone(),
                    );
                    let desc = streams.describe();
                    info!(
                        has_input = streams.has_input(),
                        has_output = streams.has_output(),
                        %desc,
                        "audio streams initialized"
                    );
                    audio_rt.telemetry.record(
                        "audio",
                        format!(
                            "Audio streams (in={}, out={})",
                            streams.has_input(),
                            streams.has_output()
                        ),
                        Some(0),
                        streams.has_input() && streams.has_output(),
                        Some(desc),
                    );
                    audio_rt.emit_telemetry();
                    loop {
                        match stop_rx.recv_timeout(Duration::from_millis(500)) {
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                                if streams.needs_reopen() =>
                            {
                                break
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                            _ => return,
                        }
                    }
                }
            });

        let transmit = Arc::clone(&self.transmit);
        let is_duplex = session.model() == LiveModel::Duplex1;
        tokio::spawn(async move {
            let mut silence_tick = tokio::time::interval(Duration::from_millis(100));
            let silence = silence_chunk_100ms();
            let mut saw_mic = false;
            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    maybe_chunk = mic_rx.recv() => {
                        match maybe_chunk {
                            Some(mut chunk) => {
                                if !transmit.load(Ordering::Acquire){chunk.fill(0);}
                                saw_mic = true;
                                session.try_send(LiveOutbound::AudioChunk(chunk));
                            }
                            None => break,
                        }
                    }
                    _ = silence_tick.tick(), if is_duplex => {
                        if !saw_mic {
                            session.try_send(LiveOutbound::AudioChunk(silence.clone()));
                        }
                        saw_mic = false;
                    }
                }
            }
        });

        Some(stop_tx)
    }

    async fn share_frame(
        &self,
        session: &LiveSession,
        h: &TaskHandle,
        cancel: &CancellationToken,
        frame: Arc<gemdive_capture::CapturedFrame>,
        bytes: Vec<u8>,
    ) -> Option<String> {
        let epoch = h.snapshot().epoch;
        let display = frame.meta.display_id;
        let Ok(obs) =
            tokio::task::spawn_blocking(move || crate::observations::Observation::new(frame)).await
        else {
            return None;
        };
        let valid = || {
            let s = h.snapshot();
            !cancel.is_cancelled()
                && s.epoch == epoch
                && !s.standby
                && s.mode != Mode::Talk
                && s.permissions.screen_recording
                && !gemdive_input::is_secure_event_input_enabled()
                && self.active_display_option().is_none_or(|id| id == display)
        };
        if !valid() || session.send(LiveOutbound::VideoFrame(bytes)).await.is_err() {
            return None;
        }
        let state = self.app.state::<crate::AppState>();
        let mut store = state.working.lock().unwrap_or_else(|e| e.into_inner());
        if !valid() {
            return None;
        }
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = format!("shared-{epoch}-{}", SEQ.fetch_add(1, Ordering::Relaxed));
        store.insert(id.clone(), obs);
        store.live = Some(id.clone());
        Some(id)
    }

    fn spawn_capture_loop(
        &self,
        handle: TaskHandle,
        session: LiveSession,
        cancel: CancellationToken,
    ) {
        let runtime = self.clone();
        let frames = Arc::clone(&self.frames);
        let active_display_id = Arc::clone(&self.active_display_id);
        tokio::spawn(async move {
            let mut gate = LiveFrameGate::new();
            let mut last_epoch = 0;
            let mut last_display_id: Option<u32> = None;
            let mut seq = 0u64;
            let mut tick = tokio::time::interval(Duration::from_millis(LIVE_STREAM_INTERVAL_MS));
            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    _ = tick.tick() => {
                        let snap = handle.snapshot();
                        if last_epoch!=snap.epoch{gate.reset();last_epoch=snap.epoch;}
                        let should_share = !snap.standby
                            && matches!(snap.mode, Mode::Watch | Mode::Do)
                            && snap.permissions.screen_recording
                            && !gemdive_input::is_secure_event_input_enabled();
                        if !should_share {
                            continue;
                        }
                        let target_display = match active_display_id.load(Ordering::Acquire) {
                            0 => resolve_display(None).map(|d| d.id),
                            id => Some(id),
                        };
                        if target_display != last_display_id {
                            gate.reset();
                            last_display_id = target_display;
                        }
                        seq += 1;
                        let ts = now_ms();
                        let frame_id = format!("f-{seq}");
                        let cached = frames.lock().ok().and_then(|c| {
                            // SCStream is event-driven on macOS 14+: while active, reuse the
                            // latest frame for this display instead of spawning screencapture.
                            if c.is_stream_active() {
                                c.latest_for(target_display)
                            } else {
                                c.get_fresh_for(ts, target_display)
                            }
                        });
                        let (next_gate, frame_and_jpeg) = tokio::task::spawn_blocking(move || {
                            let frame = match cached {
                                Some(f) => Some((f, false)),
                                None => capture_display(target_display, frame_id, ts)
                                    .ok()
                                    .map(|f| (Arc::new(f), true)),
                            };
                            let out = frame.map(|(f, is_new)| {
                                let jpeg = gate.take_if_changed(&f, ts).ok().flatten();
                                (f, is_new, jpeg)
                            });
                            (gate, out)
                        })
                        .await
                        .unwrap_or_else(|_| (LiveFrameGate::new(), None));
                        gate = next_gate;
                        if let Some((frame, is_new, jpeg)) = frame_and_jpeg {
                            let current = handle.snapshot();
                            if cancel.is_cancelled()
                                || current.standby
                                || current.mode == Mode::Talk
                                || !current.permissions.screen_recording
                                || gemdive_input::is_secure_event_input_enabled()
                            {
                                continue;
                            }
                            if is_new {
                                if let Ok(mut cache) = frames.lock() {
                                    cache.push((*frame).clone());
                                }
                            }
                            if let Some(bytes) = jpeg {
                                runtime.share_frame(&session,&handle,&cancel,frame,bytes).await;
                            }
                        }
                    }
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_inbound_loop(
        &self,
        model: LiveModel,
        api_key: String,
        handle: TaskHandle,
        session: LiveSession,
        started_at_ms: u64,
        mut inbound: mpsc::UnboundedReceiver<LiveInbound>,
        cancel: CancellationToken,
    ) {
        let playback = self.playback.clone();
        let runtime = self.clone();
        tokio::spawn(async move {
            let mut usage_tick = tokio::time::interval(Duration::from_secs(10));
            let mut raw_event_count: usize = 0;
            let mut voice_target = None;
            let mut turn = VoiceTurn::General;
            let mut progress = targeting::Progress::default();
            let mut inspection = Arc::new(Inspection::default());
            let mut last_scroll = None;
            let speech_generation = runtime.input_generation.clone();
            let mut owner = Arc::new(OnceLock::new());
            let mut pending_route_cmd: Option<tokio::task::AbortHandle> = None;
            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        if let Some(h) = pending_route_cmd.take() {
                            h.abort();
                        }
                        break;
                    }
                    _ = usage_tick.tick() => {
                        runtime.record_elapsed(&session, started_at_ms);
                    }
                    ev = inbound.recv() => {
                        let Some(ev) = ev else {
                            runtime.finish(&cancel, &handle, Some("Live socket ended unexpectedly".into()));
                            break;
                        };
                        if cancel.is_cancelled() { break; }
                        match ev {
                            LiveInbound::SessionReady { .. } => {
                                handle.send(Event::RefreshSnapshot);
                            }
                            LiveInbound::AudioDelta { pcm24k_le } => {
                                if runtime.is_do_silent(&handle) {
                                    continue;
                                }
                                if runtime.telemetry.record_first_audio_if_pending().is_some() {
                                    runtime.emit_telemetry();
                                }
                                let _slot = runtime.inner.lock().unwrap_or_else(|e| e.into_inner());
                                if cancel.is_cancelled() { break; }
                                playback.push_pcm24k_le(&pcm24k_le);
                            }
                            LiveInbound::Interrupted => {
                                runtime.flush_audio();
                            }
                            LiveInbound::UserSpeechStarted => {
                                speech_generation.fetch_add(1, Ordering::AcqRel);
                                // Do NOT auto-pause on speech onset; only explicit stop/pause
                                // voice commands, Pause/Stop buttons, or double-Esc pause the run.
                                if let Some(h) = pending_route_cmd.take() {
                                    h.abort();
                                }
                                voice_target = Some(VoiceTarget::from_snapshot(&handle.snapshot()));
                            }
                            LiveInbound::UserTranscript { text, is_final } => {
                                let slot = runtime.inner.lock().unwrap_or_else(|e| e.into_inner());
                                if cancel.is_cancelled() { break; }
                                if !is_final
                                    && gemdive_core::local_cmd::is_hard_stop_phrase(&text, true)
                                {
                                    if let Some(h) = pending_route_cmd.take() {
                                        h.abort();
                                    }
                                    runtime.telemetry.record(
                                        "interrupt",
                                        "Voice stop (session ended)",
                                        Some(0),
                                        true,
                                        None,
                                    );
                                    runtime.emit_telemetry();
                                    handle.interrupt_now(InterruptReason::StopPhrase);
                                    drop(slot);
                                    runtime.flush_audio();
                                    runtime.stop();
                                    break;
                                }
                                voice_target.get_or_insert_with(|| VoiceTarget::from_snapshot(&handle.snapshot()));
                                handle.send(Event::SetTranscript(Some(format!("You: {text}"))));
                                if is_final {
                                    speech_generation.fetch_add(1, Ordering::AcqRel);
                                    runtime.typed_turn.lock().unwrap_or_else(|e| e.into_inner()).take();
                                    if let Some(route) = pending_route_cmd.take() { route.abort(); }
                                    owner = Arc::new(OnceLock::new());
                                    runtime.recent_local_actions.lock().unwrap_or_else(|e| e.into_inner()).clear();
                                    turn = turn.next(&text);
                                    progress = targeting::Progress::default();
                                    inspection = Arc::new(Inspection::default());
                                    let previous_scroll = last_scroll.take();
                                    runtime.telemetry.mark_turn_start();
                                    let mut target = voice_target.take().unwrap_or(VoiceTarget::None);
                                    if matches!(target, VoiceTarget::None) {
                                        target = VoiceTarget::from_snapshot(&handle.snapshot());
                                    }
                                    match gemdive_core::parse_local_command(&text) {
                                        Some(LocalCommand::Interrupt(reason)) => {
                                            if let Some(h) = pending_route_cmd.take() {
                                                h.abort();
                                            }
                                            handle.interrupt_now(reason);
                                            if reason.is_hard_stop() {
                                                runtime.telemetry.record(
                                                    "interrupt",
                                                    "Voice stop (session ended)",
                                                    Some(0),
                                                    true,
                                                    None,
                                                );
                                                runtime.emit_telemetry();
                                                drop(slot);
                                                runtime.flush_audio();
                                                runtime.stop();
                                                break;
                                            }
                                        }
                                        Some(LocalCommand::OpenApp(app_name)) if turn == VoiceTurn::General => {
                                            let app_turn = owner.clone();
                                            record_local_action(
                                                &runtime.recent_local_actions,
                                                gemdive_core::local_cmd::action_fingerprint(
                                                    &ActionKind::OpenApp {
                                                        name: app_name.clone(),
                                                    },
                                                ),
                                            );
                                            let app_for_open = app_name.clone();
                                            let rt = runtime.clone();
                                            let c = cancel.clone();
                                            let sess = session.clone();
                                            let h = handle.clone();
                                            let t_open = Instant::now();
                                            tokio::spawn(async move {
                                                let app_handle = rt.app.clone();
                                                let res = tokio::task::spawn_blocking(move || {
                                                    let opened = crate::launch_app(&app_for_open)?;
                                                    let switched = crate::follow_app_display(
                                                        &app_handle,
                                                        &opened,
                                                        8,
                                                        75,
                                                    );
                                                    Ok::<_, String>((opened, switched))
                                                })
                                                .await;
                                                if c.is_cancelled() {
                                                    return;
                                                }
                                                if let Ok(Ok((opened, switched))) = res {
                                                    record_local_action(
                                                        &rt.recent_local_actions,
                                                        gemdive_core::local_cmd::action_fingerprint(
                                                            &ActionKind::OpenApp {
                                                                name: opened.clone(),
                                                            },
                                                        ),
                                                    );
                                                    let _ = app_turn.set(Executor::LocalApp);
                                                    let detail = if let Some(info) = switched {
                                                        if gemdive_input::is_screen_recording_granted()
                                                            && !gemdive_input::is_secure_event_input_enabled()
                                                        {
                                                            let did = info.id;
                                                            let ts = now_ms();
                                                            if let Ok(Some((frame, jpeg))) =
                                                                tokio::task::spawn_blocking(move || {
                                                                    let f = capture_display(
                                                                        Some(did),
                                                                        format!("open-{did}-{ts}"),
                                                                        ts,
                                                                    )
                                                                    .ok()?;
                                                                    let j = f.encode_live_jpeg().ok()?;
                                                                    Some((Arc::new(f), j))
                                                                })
                                                                .await
                                                            {
                                                                rt.share_frame(
                                                                    &sess,
                                                                    &h,
                                                                    &c,
                                                                    frame,
                                                                    (*jpeg).clone(),
                                                                )
                                                                .await;
                                                            }
                                                        }
                                                        format!("display {}", info.index)
                                                    } else {
                                                        "instant".into()
                                                    };
                                                    rt.telemetry.record(
                                                        "local_cmd",
                                                        format!("Open: {opened}"),
                                                        Some(t_open.elapsed().as_millis() as u64),
                                                        true,
                                                        Some(detail),
                                                    );
                                                    rt.emit_telemetry();
                                                }
                                            });
                                        }
                                        Some(LocalCommand::SetMode(mode)) => {
                                            if mode == Mode::Do {
                                                runtime.set_do_mode_silent(true);
                                            }
                                            handle.send(Event::SetMode(mode));
                                        }
                                        _ => {
                                            let snap = handle.snapshot();
                                            let scroll = previous_scroll.as_ref().and_then(
                                                |(epoch, revision, cmd)| (*epoch == snap.epoch && *revision == snap.revision).then_some(cmd)
                                            );
                                            let commands = gemdive_core::local_cmd::fast_do_commands(&text, scroll);
                                            let mut fired = false;
                                            for cmd in commands {
                                                if !try_dispatch_fast_do_action(
                                                    &runtime.app, &handle, &runtime.recent_local_actions,
                                                    &runtime.telemetry, cmd.clone(),
                                                ) { break; }
                                                fired = true;
                                                turn = VoiceTurn::Local;
                                                if matches!(cmd, LocalCommand::Action { action: ActionKind::Scroll { .. }, .. }) {
                                                    last_scroll = Some((snap.epoch, snap.revision, cmd));
                                                }
                                            }
                                            if !fired {
                                                if let Some(event) = target.command(&text, now_ms()) {
                                                    if matches!(
                                                        event,
                                                        Event::ApproveBrief { .. } | Event::ApproveSession { .. }
                                                    ) {
                                                        runtime.set_do_mode_silent(true);
                                                    }
                                                    if let Event::ConsentDecision { now_ms, .. } = &event {
                                                        runtime.app.state::<crate::AppState>().last_approved_ms.store(*now_ms, std::sync::atomic::Ordering::Release);
                                                    }
                                                    handle.send(event);
                                                } else {
                                                    let snap = handle.snapshot();
                                                    if !snap.standby
                                                        && matches!(snap.mode, Mode::Talk | Mode::Watch)
                                                        && gemdive_core::local_cmd::has_explicit_action_intent(&text)
                                                    {
                                                        runtime.set_do_mode_silent(true);
                                                        handle.send(Event::SetMode(Mode::Do));
                                                        runtime.telemetry.record(
                                                            "local_cmd",
                                                            "Auto-mode → do",
                                                            Some(0),
                                                            true,
                                                            None,
                                                        );
                                                        runtime.emit_telemetry();
                                                    } else if turn == VoiceTurn::General && should_route_with_decision2(&text)
                                                        && !snap.standby
                                                        && snap.mode == Mode::Do
                                                        && snap.phase == TaskPhase::Running
                                                        && snap.gate_open
                                                        && snap.pending_consent.is_none()
                                                        && snap.permissions.accessibility
                                                    {
                                                        if let Some(prev) = pending_route_cmd.take() {
                                                            prev.abort();
                                                        }
                                                        let app = runtime.app.clone();
                                                        let key = api_key.clone();
                                                        let h = handle.clone();
                                                        let mem = runtime.memory.clone();
                                                        let tel = Arc::clone(&runtime.telemetry);
                                                        let route_owner = owner.clone();
                                                        let c = cancel.clone();
                                                        let prompt = text.clone();
                                                        let run=h.begin_planning();
                                                        let task = tokio::spawn(async move {
                                                            if !run.matches(&h.snapshot()){return}
                                                            crate::decision_bridge::route_and_execute_do_prompt(
                                                                &app,
                                                                &key,
                                                                &h,
                                                                &mem,
                                                                &tel,
                                                                &prompt,
                                                                false,
                                                                || route_owner.set(Executor::Decision).is_ok(),
                                                                &c,
                                                            ).await;
                                                        });
                                                        pending_route_cmd = Some(task.abort_handle());
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            LiveInbound::ModelTranscript { text, .. } => {
                                if runtime.is_do_silent(&handle) {
                                    continue;
                                }
                                if runtime
                                    .telemetry
                                    .record_first_transcript_if_pending()
                                    .is_some()
                                {
                                    runtime.emit_telemetry();
                                }
                                handle.send(Event::SetTranscript(Some(format!("Gem: {text}"))));
                            }
                            LiveInbound::ToolCall { call_id, name, arguments } => {
                                let t_tool = now_ms();
                                if let Some(text) = runtime.typed_turn.lock().unwrap_or_else(|e| e.into_inner()).take() {
                                    if let Some(route) = pending_route_cmd.take() { route.abort(); }
                                    runtime.recent_local_actions.lock().unwrap_or_else(|e| e.into_inner()).clear();
                                    turn = turn.next(&text);
                                    progress = targeting::Progress::default();
                                    owner = Arc::new(OnceLock::new());
                                    inspection = Arc::new(Inspection::default());
                                    last_scroll = None;
                                }
                                let outcome = if let Some(output) = progress.guard(&turn, &name, &arguments)
                                    .or_else(|| turn.guard(&name)) {
                                    immediate(output)
                                } else if is_execution_tool(&name) && !live_owns(&owner) {
                                    immediate(json!({"ok":true,"silent":true,"deduplicated":true,
                                        "instruction":"Another executor owns this command. Wait for new input."}))
                                } else {
                                    let _slot = runtime.inner.lock().unwrap_or_else(|e| e.into_inner());
                                    if cancel.is_cancelled() { break; }
                                    handle_tool_call(
                                        &runtime.app,
                                        &handle,
                                        &runtime.frames,
                                        &runtime.active_display_id,
                                        &runtime.recent_local_actions,
                                        &turn,
                                        &inspection,
                                        &call_id,
                                        &name,
                                        &arguments,
                                    )
                                };
                                match &outcome {
                                    ToolOutcome::WaitStep { .. } => progress.submitted(&name, &arguments),
                                    ToolOutcome::Inspect(_) => progress.inspected(),
                                    ToolOutcome::Immediate { output, .. }
                                        if matches!(name.as_str(), "inspect" | "click_element" | "request_step")
                                            && output.get("error").is_some() => progress.rejected(),
                                    _ => {}
                                }
                                match outcome {
                                    ToolOutcome::Finish => {
                                        let generation = speech_generation.clone();
                                        let started = generation.load(Ordering::Acquire);
                                        let h = handle.clone();
                                        let session = session.clone();
                                        let key = api_key.clone();
                                        let cancel = cancel.clone();
                                        let rt = runtime.clone();
                                        let display = rt.active_display_option();
                                        let s = h.snapshot();
                                        tokio::spawn(async move {
                                            let epoch = s.epoch;
                                            let Some(brief) = s.active_brief.clone() else {
                                                let _ = session
                                                    .send(LiveOutbound::ToolResult {
                                                        call_id,
                                                        name,
                                                        is_error: true,
                                                        output: json!({"verified": false, "error": "No active brief"}),
                                                    })
                                                    .await;
                                                return;
                                            };

                                            // 1. Multimodal Decision 2 pre-check BEFORE closing the gate:
                                            // enforce strict privacy/TOCTOU checks before capturing AND before
                                            // uploading so Talk/Standby/SecureInput/pause never leak a frame.
                                            let pre_allowed = || {
                                                let cur = h.snapshot();
                                                !cancel.is_cancelled()
                                                    && rt.active_display_option() == display
                                                    && generation.load(Ordering::Acquire) == started
                                                    && cur.completed_steps == s.completed_steps
                                                    && cur.revision == s.revision
                                                    && cur.epoch == epoch
                                                    && !cur.standby
                                                    && cur.mode == Mode::Do
                                                    && cur.phase == TaskPhase::Running
                                                    && cur.gate_open
                                                    && cur.pending_consent.is_none()
                                                    && cur.permissions.screen_recording
                                                    && !gemdive_input::is_secure_event_input_enabled()
                                            };
                                            if !pre_allowed() {
                                                if !cancel.is_cancelled() {
                                                    let _ = session
                                                        .send(LiveOutbound::ToolResult {
                                                            call_id,
                                                            name,
                                                            is_error: true,
                                                            output: json!({"verified": false, "error": "Task state or privacy mode does not allow verification"}),
                                                        })
                                                        .await;
                                                }
                                                return;
                                            }
                                            let pre_obs = crate::observations::settled(display, "pre-finish".into()).await;
                                            if !pre_allowed() {
                                                if !cancel.is_cancelled() {
                                                    let _ = session
                                                        .send(LiveOutbound::ToolResult {
                                                            call_id,
                                                            name,
                                                            is_error: true,
                                                            output: json!({"verified": false, "error": "Task state or privacy mode changed during verification"}),
                                                        })
                                                        .await;
                                                }
                                                return;
                                            }
                                            let pre_jpeg = match &pre_obs {
                                                Some(o) => {
                                                    let f = Arc::clone(&o.frame);
                                                    tokio::task::spawn_blocking(move || f.encode_live_jpeg())
                                                        .await
                                                        .ok()
                                                        .and_then(Result::ok)
                                                }
                                                None => None,
                                            };
                                            if let (Some(obs), Some(jpeg)) = (pre_obs, pre_jpeg) {
                                                if !pre_allowed() {
                                                    if !cancel.is_cancelled() {
                                                        let _ = session
                                                            .send(LiveOutbound::ToolResult {
                                                                call_id,
                                                                name,
                                                                is_error: true,
                                                                output: json!({"verified": false, "error": "Task state or privacy mode changed during verification"}),
                                                            })
                                                            .await;
                                                    }
                                                    return;
                                                }
                                                if let Ok(pre) = gemdive_gemini::decision::verify_and_drive_task(
                                                    &key,
                                                    &brief.goal,
                                                    Some(&brief.success_check),
                                                    &[],
                                                    &[],
                                                    &jpeg,
                                                )
                                                .await
                                                {
                                                    if cancel.is_cancelled() {
                                                        return;
                                                    }
                                                    let _ = rt.memory.record_usage(&UsageEntry {
                                                        request_id: format!("d2pf-{}", now_ms()),
                                                        model: gemdive_gemini::MODEL_DECISION_2.into(),
                                                        duplex_seconds: 0,
                                                        input_tokens: pre.usage.input_tokens,
                                                        output_tokens: pre.usage.output_tokens,
                                                        recorded_at_ms: now_ms(),
                                                    });
                                                    if !pre_allowed() {
                                                        let _ = session
                                                            .send(LiveOutbound::ToolResult {
                                                                call_id,
                                                                name,
                                                                is_error: true,
                                                                output: json!({"verified": false, "error": "Task state changed before verification completed"}),
                                                            })
                                                            .await;
                                                        return;
                                                    }
                                                    if pre.done_prob < 0.80 || pre.blocked_prob >= 0.50 {
                                                        rt.share_frame(&session, &h, &cancel, obs.frame, (*jpeg).clone()).await;
                                                        rt.telemetry.record(
                                                            "decision2",
                                                            "Finish pre-check → not done",
                                                            None,
                                                            true,
                                                            Some(format!("done={:.2} next={}", pre.done_prob, pre.next_choice)),
                                                        );
                                                        rt.emit_telemetry();
                                                        let _ = session
                                                            .send(LiveOutbound::ToolResult {
                                                                call_id,
                                                                name,
                                                                is_error: true,
                                                                output: json!({
                                                                    "verified": false,
                                                                    "done_prob": pre.done_prob,
                                                                    "blocked_prob": pre.blocked_prob,
                                                                    "suggested_next": pre.next_choice,
                                                                    "message": "The original plan is unverified. Do not repeat a delivered action or resume an earlier instruction. Only continue if the latest user request explicitly needs more steps."
                                                                }),
                                                            })
                                                            .await;
                                                        return;
                                                    }
                                                }
                                            }

                                            // 2. Task looks complete — re-read latest snapshot so `completed_steps`
                                            // is fresh and enforce full privacy/display predicates before closing the
                                            // input gate (invariant 12) for final read-only multimodal confirmation.
                                            let pre_verify = h.snapshot();
                                            if !pre_allowed() || pre_verify.executing {
                                                if !cancel.is_cancelled() {
                                                    let _ = session
                                                        .send(LiveOutbound::ToolResult {
                                                            call_id,
                                                            name,
                                                            is_error: true,
                                                            output: json!({"verified": false, "error": "Task state changed, privacy mode switched, or another step is executing"}),
                                                        })
                                                        .await;
                                                }
                                                return;
                                            }
                                            let mut rx = h.subscribe();
                                            h.send(Event::BeginVerification {
                                                epoch,
                                                completed: pre_verify.completed_steps,
                                            });
                                            let check = async {
                                                let closed = rx
                                                    .wait_for(|v| !v.gate_open || v.epoch != epoch)
                                                    .await
                                                    .ok()?
                                                    .clone();
                                                if closed.epoch != epoch
                                                    || closed.phase != TaskPhase::Running
                                                    || closed.pending_consent.is_some()
                                                {
                                                    return None;
                                                }
                                                let obs = crate::observations::settled(display, "finish".into()).await?;
                                                let f = Arc::clone(&obs.frame);
                                                let jpeg = tokio::task::spawn_blocking(move || f.encode_live_jpeg())
                                                    .await
                                                    .ok()?
                                                    .ok()?;
                                                let current = h.snapshot();
                                                if cancel.is_cancelled()
                                                    || rt.active_display_option() != display
                                                    || current.epoch != epoch
                                                    || current.mode != Mode::Do
                                                    || !current.permissions.screen_recording
                                                    || gemdive_input::is_secure_event_input_enabled()
                                                {
                                                    return None;
                                                }
                                                let v = gemdive_gemini::decision::verify_and_drive_task(
                                                    &key,
                                                    &brief.goal,
                                                    Some(&brief.success_check),
                                                    &[],
                                                    &[],
                                                    &jpeg,
                                                )
                                                .await
                                                .ok()?;
                                                (v.done_prob >= 0.80 && v.blocked_prob < 0.5).then_some(())
                                            };
                                            let ok = matches!(
                                                tokio::time::timeout(Duration::from_secs(6), check).await,
                                                Ok(Some(()))
                                            );
                                            if cancel.is_cancelled() {
                                                return;
                                            }
                                            let current = h.snapshot();
                                            let ok = ok
                                                && rt.active_display_option() == display
                                                && current.epoch == epoch
                                                && !current.gate_open
                                                && current.pending_consent.is_none();
                                            if ok {
                                                h.send(Event::TaskCompleted { epoch });
                                            } else if current.epoch == epoch && current.pending_consent.is_none() {
                                                h.interrupt_now(InterruptReason::VerificationFailed);
                                            }
                                            let _ = session
                                                .send(LiveOutbound::ToolResult {
                                                    call_id,
                                                    name,
                                                    is_error: !ok,
                                                    output: json!({"verified":ok,"do_not_repeat":true}),
                                                })
                                                .await;
                                        });
                                    }
                                    ToolOutcome::Inspect(region) => {
                                        let inspection = inspection.clone();
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        let h = handle.clone();
                                        let rt = runtime.clone();
                                        let display = rt.active_display_option();
                                        let epoch = h.snapshot().epoch;
                                        tokio::spawn(async move {
                                            let jpeg = tokio::task::spawn_blocking(move || {
                                                let f = capture_display(display, "detail".into(), now_ms()).ok()?;
                                                if display.is_some_and(|id| f.meta.display_id != id) {
                                                    return None;
                                                }
                                                let sx = f.width as f64 / 1000.;
                                                let sy = f.height as f64 / 1000.;
                                                gemdive_capture::crop_jpeg(
                                                    &f,
                                                    Rect {
                                                        x: region.x * sx,
                                                        y: region.y * sy,
                                                        width: region.width * sx,
                                                        height: region.height * sy,
                                                    },
                                                    0,
                                                    92,
                                                )
                                                .ok().map(|bytes| (bytes, crate::observations::Observation::new(Arc::new(f))))
                                            })
                                            .await
                                            .ok()
                                            .flatten();
                                            let s = h.snapshot();
                                            let mut sent = false;
                                            let mut inspected_id = None;
                                            if let Some((bytes, obs)) = jpeg.filter(|_| {
                                                !cancel.is_cancelled()
                                                    && !s.standby
                                                    && s.mode != Mode::Talk
                                                    && s.epoch == epoch
                                                    && s.permissions.screen_recording
                                                    && rt.active_display_option() == display
                                                    && !gemdive_input::is_secure_event_input_enabled()
                                            }) {
                                                sent = session.send(LiveOutbound::VideoFrame(bytes)).await.is_ok();
                                                let current = h.snapshot();
                                                if sent && !cancel.is_cancelled() && current.epoch == epoch
                                                    && !current.standby && current.mode != Mode::Talk
                                                    && current.permissions.screen_recording
                                                    && rt.active_display_option() == display
                                                    && !gemdive_input::is_secure_event_input_enabled() {
                                                    let crop = obs.frame.meta.crop;
                                                    let bounds = Rect {
                                                        x: crop.x + region.x * crop.width / 1000.,
                                                        y: crop.y + region.y * crop.height / 1000.,
                                                        width: region.width * crop.width / 1000.,
                                                        height: region.height * crop.height / 1000.,
                                                    };
                                                    static DETAIL_SEQ: AtomicU64 = AtomicU64::new(0);
                                                    let id = format!("shared-{epoch}-detail-{}", DETAIL_SEQ.fetch_add(1, Ordering::Relaxed));
                                                    let state = rt.app.state::<crate::AppState>();
                                                    let mut store = state.working.lock().unwrap_or_else(|e| e.into_inner());
                                                    store.insert(id.clone(), obs);
                                                    *inspection.target.lock().unwrap_or_else(|e| e.into_inner()) = Some((id.clone(), bounds));
                                                    inspected_id = Some(id);
                                                }
                                            }
                                            if !cancel.is_cancelled() {
                                                let _ = session
                                                    .send(LiveOutbound::ToolResult {
                                                        call_id,
                                                        name,
                                                        is_error: !sent,
                                                        output: json!({"ok":sent,"region":region,"read_only":true,"observation_id":inspected_id,"instruction":"This is a detail crop. Use full-display coordinates for actions, or explicitly set coordinate_space to inspection for points within this crop."}),
                                                    })
                                                    .await;
                                            }
                                        });
                                    }
                                    ToolOutcome::WaitApproval { revision, auto_gate } => {
                                        // Complete the tool call after approval, without blocking audio,
                                        // transcripts or spoken stop commands while the user reviews.
                                        // For non-sensitive proposals, also run a ~150 ms Decision 2
                                        // risk gate in parallel to auto-approve strictly safe tasks.
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        let runtime = runtime.clone();
                                        let handle = handle.clone();
                                        let key = api_key.clone();
                                        let snapshots = handle.subscribe();
                                        if let Some((goal, allowed_apps)) = auto_gate {
                                            let gate_rt = runtime.clone();
                                            let gate_handle = handle.clone();
                                            let gate_cancel = cancel.clone();
                                            tokio::spawn(async move {
                                                let t_gate = Instant::now();
                                                let res = tokio::select! {
                                                    biased;
                                                    _ = gate_cancel.cancelled() => return,
                                                    r = gemdive_gemini::decision::decide_task_risk(&key, &goal, &allowed_apps) => r,
                                                };
                                                if gate_cancel.is_cancelled() {
                                                    return;
                                                }
                                                let ms = t_gate.elapsed().as_millis() as u64;
                                                match res {
                                                    Ok(r) => {
                                                        let _ = gate_rt.memory.record_usage(&UsageEntry {
                                                            request_id: format!("d2g-{}", now_ms()),
                                                            model: gemdive_gemini::MODEL_DECISION_2.into(),
                                                            duplex_seconds: 0,
                                                            input_tokens: r.usage.input_tokens,
                                                            output_tokens: r.usage.output_tokens,
                                                            recorded_at_ms: now_ms(),
                                                        });
                                                        let safe = r.risk == gemdive_gemini::decision::TaskRisk::Safe
                                                            && r.confidence >= 0.70
                                                            && r.margin >= 0.35
                                                            && r.needs_approval_prob <= 0.25;
                                                        let label = if safe {
                                                            "Gate → auto-approved"
                                                        } else {
                                                            "Gate → ask user"
                                                        };
                                                        gate_rt.telemetry.record(
                                                            "decision2",
                                                            label,
                                                            Some(ms),
                                                            true,
                                                            Some(format!(
                                                                "conf={:.2} margin={:.2} risk={:.2}",
                                                                r.confidence, r.margin, r.needs_approval_prob
                                                            )),
                                                        );
                                                        gate_rt.emit_telemetry();
                                                        if safe {
                                                            let cur = gate_handle.snapshot();
                                                            if !cur.standby
                                                                && cur.phase == TaskPhase::Ready
                                                                && cur.revision == revision
                                                                && cur.permissions.accessibility
                                                            {
                                                                gate_rt.set_do_mode_silent(true);
                                                                gate_handle.send(Event::ApproveBrief { revision });
                                                            }
                                                        }
                                                    }
                                                    Err(err) => {
                                                        warn!(%err, "Decision 2 approval gate failed; waiting for user");
                                                        gate_rt.telemetry.record(
                                                            "decision2",
                                                            "Gate → ask user (err)",
                                                            Some(ms),
                                                            false,
                                                            Some(err.to_string()),
                                                        );
                                                        gate_rt.emit_telemetry();
                                                    }
                                                }
                                            });
                                        }
                                        tokio::spawn(async move {
                                            tokio::select! {
                                                biased;
                                                _ = cancel.cancelled() => (),
                                                mut output = approval_result(snapshots, revision) => {
                                                    if !cancel.is_cancelled() {
                                                        let dur = now_ms().saturating_sub(t_tool);
                                                        if output.get("ok") == Some(&Value::Bool(true)) {
                                                            output["silent"] = Value::Bool(true);
                                                            let cur_snap = handle.snapshot();
                                                            let cur_disp = resolve_display(
                                                                runtime.active_display_option(),
                                                            );
                                                            if let Some(obs_id) = cur_disp.as_ref().and_then(|d| {
                                                                runtime
                                                                    .app
                                                                    .state::<crate::AppState>()
                                                                    .working
                                                                    .lock()
                                                                    .ok()
                                                                    .and_then(|w| w.live_id(cur_snap.epoch, d.id))
                                                            }) {
                                                                output["observation_id"] = json!(obs_id);
                                                            }
                                                            let displays = list_displays();
                                                            if displays.len() > 1 {
                                                                let active_idx = cur_disp
                                                                    .map_or(1, |d| d.index);
                                                                output["active_display"] =
                                                                    json!(active_idx);
                                                                output["displays"] =
                                                                    json!(displays_json(&displays));
                                                            }
                                                        }
                                                        let err = output.get("error").and_then(Value::as_str).map(ToString::to_string);
                                                        let is_error = err.is_some();
                                                        runtime.telemetry.record(
                                                            "tool_call",
                                                            format!("Tool: {name}"),
                                                            Some(dur),
                                                            !is_error,
                                                            err.or_else(|| Some("approved".into())),
                                                        );
                                                        runtime.emit_telemetry();
                                                        let _ = session.send(LiveOutbound::ToolResult {
                                                            call_id, name, is_error, output,
                                                        }).await;
                                                    }
                                                }
                                            }
                                        });
                                    }
                                    ToolOutcome::WaitStep { epoch, step_id, timeout_ms, detail } => {
                                        // Wait for dispatch + verification off the inbound loop so audio
                                        // and stop commands stay instant, then send a fresh frame + result.
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        let runtime = runtime.clone();
                                        let snapshots = handle.subscribe();
                                        let h=handle.clone();
                                        let frames = Arc::clone(&runtime.frames);
                                        let step_id_key = step_id.clone();
                                        tokio::spawn(async move {
                                            tokio::select! {
                                                biased;
                                                _ = cancel.cancelled() => (),
                                                mut output = step_result(snapshots, epoch, step_id, Duration::from_millis(timeout_ms)) => {
                                                    if !cancel.is_cancelled() {
                                                        if let Some(extra) = runtime
                                                            .app
                                                            .state::<crate::AppState>()
                                                            .step_outputs
                                                            .lock()
                                                            .ok()
                                                            .and_then(|mut m| m.remove(&step_id_key))
                                                        {
                                                            output["output"] = extra;
                                                        }
                                                        let err = output.get("error").and_then(Value::as_str).map(ToString::to_string);
                                                        let is_error = err.is_some();
                                                        let recoverable = output.get("recoverable") == Some(&Value::Bool(true));
                                                        let mut enc_ms: Option<u64> = None;
                                                        // Share a fresh frame after success OR recoverable step failure
                                                        // (while the run is still armed) so Live sees the updated screen
                                                        // and can adapt without pausing.
                                                        if !is_error || recoverable {
                                                            let target_display = runtime.active_display_option();
                                                            if let Some(frame) = frames.lock().ok().and_then(|c| c.latest_for(target_display)) {
                                                                let original=frame.clone();
                                                                let t_enc = Instant::now();
                                                                if let Ok(Ok(jpeg)) = tokio::task::spawn_blocking(move || {
                                                                    frame.encode_live_jpeg()
                                                                }).await {
                                                                    enc_ms = Some(t_enc.elapsed().as_millis() as u64);
                                                                    if let Some(obs_id) = runtime.share_frame(&session,&h,&cancel,original,(*jpeg).clone()).await {
                                                                        output["observation_id"] = json!(obs_id);
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        let dur = now_ms().saturating_sub(t_tool);
                                                        let info_detail = match enc_ms {
                                                            Some(e) => format!("{detail} · enc={e}ms"),
                                                            None => detail,
                                                        };
                                                        runtime.telemetry.record(
                                                            "tool_call",
                                                            format!("Tool: {name}"),
                                                            Some(dur),
                                                            !is_error,
                                                            err.or(Some(info_detail)),
                                                        );
                                                        runtime.emit_telemetry();
                                                        let _ = session.send(LiveOutbound::ToolResult {
                                                            call_id, name, is_error, output,
                                                        }).await;
                                                    }
                                                }
                                            }
                                        });
                                    }
                                    ToolOutcome::WaitBatch { epoch, step_ids, timeout_ms, detail } => {
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        let runtime = runtime.clone();
                                        let snapshots = handle.subscribe();
                                        let h = handle.clone();
                                        let frames = Arc::clone(&runtime.frames);
                                        tokio::spawn(async move {
                                            tokio::select! {
                                                biased;
                                                _ = cancel.cancelled() => (),
                                                mut output = batch_result(snapshots, epoch, step_ids.clone(), Duration::from_millis(timeout_ms)) => {
                                                    if !cancel.is_cancelled() {
                                                        let mut outputs_map = serde_json::Map::new();
                                                        if let Ok(mut map) = runtime
                                                            .app
                                                            .state::<crate::AppState>()
                                                            .step_outputs
                                                            .lock()
                                                        {
                                                            for sid in &step_ids {
                                                                if let Some(v) = map.remove(sid) {
                                                                    outputs_map.insert(sid.clone(), v);
                                                                }
                                                            }
                                                        }
                                                        if !outputs_map.is_empty() {
                                                            output["outputs"] = Value::Object(outputs_map);
                                                        }
                                                        let is_error = output.get("ok") != Some(&Value::Bool(true));
                                                        let recoverable = output.get("recoverable") == Some(&Value::Bool(true));
                                                        if !is_error || recoverable {
                                                            let target_display = runtime.active_display_option();
                                                            if let Some(frame) = frames.lock().ok().and_then(|c| c.latest_for(target_display)) {
                                                                let original = frame.clone();
                                                                if let Ok(Ok(jpeg)) = tokio::task::spawn_blocking(move || {
                                                                    frame.encode_live_jpeg()
                                                                }).await {
                                                                    if let Some(obs_id) = runtime.share_frame(&session, &h, &cancel, original, (*jpeg).clone()).await {
                                                                        output["observation_id"] = json!(obs_id);
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        let dur = now_ms().saturating_sub(t_tool);
                                                        runtime.telemetry.record(
                                                            "tool_call",
                                                            format!("Tool: {name}"),
                                                            Some(dur),
                                                            !is_error,
                                                            Some(detail),
                                                        );
                                                        runtime.emit_telemetry();
                                                        let _ = session.send(LiveOutbound::ToolResult {
                                                            call_id, name, is_error, output,
                                                        }).await;
                                                    }
                                                }
                                            }
                                        });
                                    }
                                    ToolOutcome::ReadScreenText(region) => {
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        let runtime = runtime.clone();
                                        let frames = Arc::clone(&runtime.frames);
                                        tokio::spawn(async move {
                                            let active_display = runtime.active_display_option();
                                            let ts = now_ms();
                                            let cached = frames
                                                .lock()
                                                .ok()
                                                .and_then(|c| c.get_fresh_for(ts, active_display));
                                            let frame = match cached {
                                                Some(f) => Some(f),
                                                None => tokio::task::spawn_blocking(move || {
                                                    capture_display(active_display, format!("ocr-{ts}"), ts).ok().map(Arc::new)
                                                })
                                                .await
                                                .ok()
                                                .flatten(),
                                            };
                                            let output = match frame {
                                                Some(f) => {
                                                    let scaled = region.map(|r| Rect {
                                                        x: f.meta.crop.width * (r.x.clamp(0.0, 1000.0) / 1000.0) * f.meta.scale,
                                                        y: f.meta.crop.height * (r.y.clamp(0.0, 1000.0) / 1000.0) * f.meta.scale,
                                                        width: f.meta.crop.width * (r.width.clamp(1.0, 1000.0) / 1000.0) * f.meta.scale,
                                                        height: f.meta.crop.height * (r.height.clamp(1.0, 1000.0) / 1000.0) * f.meta.scale,
                                                    });
                                                    match tokio::task::spawn_blocking(move || gemdive_capture::recognize_text(&f, scaled)).await {
                                                        Ok(Ok(lines)) => {
                                                            let text = lines.join("\n");
                                                            json!({"ok": true, "lines": lines, "text": text})
                                                        }
                                                        Ok(Err(err)) => json!({"ok": false, "error": err.to_string()}),
                                                        Err(err) => json!({"ok": false, "error": err.to_string()}),
                                                    }
                                                }
                                                None => json!({"ok": false, "error": "Unable to capture screen for OCR"}),
                                            };
                                            if !cancel.is_cancelled() {
                                                let is_error = output.get("ok") != Some(&Value::Bool(true));
                                                let _ = session.send(LiveOutbound::ToolResult {
                                                    call_id, name, is_error, output,
                                                }).await;
                                            }
                                        });
                                    }
                                    ToolOutcome::PromotedMcp { fn_name, arguments } => {
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        let runtime = runtime.clone();
                                        let h = handle.clone();
                                        let mcp = runtime.app.state::<crate::AppState>().mcp.clone();
                                        tokio::spawn(async move {
                                            let tools = mcp.list_tools().await;
                                            let resolved = tools
                                                .iter()
                                                .find(|t| {
                                                    gemdive_gemini::live::encode_mcp_tool_name(
                                                        &t.server,
                                                        &t.name,
                                                    ) == fn_name
                                                })
                                                .map(|t| (t.server.clone(), t.name.clone()))
                                                .or_else(|| {
                                                    gemdive_gemini::live::parse_mcp_tool_name(&fn_name)
                                                });
                                            let Some((server, tool)) = resolved else {
                                                if !cancel.is_cancelled() {
                                                    let _ = session
                                                        .send(LiveOutbound::ToolResult {
                                                            call_id,
                                                            name,
                                                            is_error: true,
                                                            output: json!({"ok": false, "error": format!("MCP tool `{fn_name}` not found")}),
                                                        })
                                                        .await;
                                                }
                                                return;
                                            };
                                            let snap = h.snapshot();
                                            let Some(brief) = snap.active_brief.as_ref().filter(|_| {
                                                snap.gate_open
                                                    && snap.phase == TaskPhase::Running
                                                    && snap.mode == Mode::Do
                                            }) else {
                                                if !cancel.is_cancelled() {
                                                    let _ = session
                                                        .send(LiveOutbound::ToolResult {
                                                            call_id,
                                                            name,
                                                            is_error: true,
                                                            output: json!({"ok": false, "error": "Do task must be approved and running"}),
                                                        })
                                                        .await;
                                                }
                                                return;
                                            };
                                            let eff = gemdive_core::guard::classify_mcp_tool(&server, &tool);
                                            let step_id = format!("live-mcp-{}-{}", call_id, now_ms());
                                            let step_id_key = step_id.clone();
                                            let detail = format!("mcp:{server}/{tool}");
                                            let epoch = snap.epoch;
                                            let snapshots = h.subscribe();
                                            h.send(Event::SubmitProposal {
                                                proposal: Proposal {
                                                    task_id: brief.task_id.clone(),
                                                    revision: snap.revision,
                                                    epoch,
                                                    step_id: step_id.clone(),
                                                    observation_id: format!("cap-{epoch}"),
                                                    label: format!("MCP {server}/{tool}"),
                                                    target: None,
                                                    action: ActionKind::InvokeTool {
                                                        server: server.clone(),
                                                        tool,
                                                        arguments,
                                                    },
                                                    effect: eff,
                                                    expected_result: format!("Invoke {detail}"),
                                                },
                                                now_ms: now_ms(),
                                                target_context: format!("MCP · {server}"),
                                            });
                                            tokio::select! {
                                                biased;
                                                _ = cancel.cancelled() => (),
                                                mut output = step_result(snapshots, epoch, step_id, Duration::from_secs(65)) => {
                                                    if !cancel.is_cancelled() {
                                                        if let Some(extra) = runtime
                                                            .app
                                                            .state::<crate::AppState>()
                                                            .step_outputs
                                                            .lock()
                                                            .ok()
                                                            .and_then(|mut m| m.remove(&step_id_key))
                                                        {
                                                            output["output"] = extra;
                                                        }
                                                        let is_error = output.get("ok") != Some(&Value::Bool(true));
                                                        let _ = session
                                                            .send(LiveOutbound::ToolResult {
                                                                call_id,
                                                                name,
                                                                is_error,
                                                                output,
                                                            })
                                                            .await;
                                                    }
                                                }
                                            }
                                        });
                                    }
                                    ToolOutcome::ListMcpTools => {
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        let mcp = runtime.app.state::<crate::AppState>().mcp.clone();
                                        tokio::spawn(async move {
                                            let tools = mcp.list_tools().await;
                                            if !cancel.is_cancelled() {
                                                let _ = session
                                                    .send(LiveOutbound::ToolResult {
                                                        call_id,
                                                        name,
                                                        is_error: false,
                                                        output: json!({
                                                            "ok": true,
                                                            "count": tools.len(),
                                                            "tools": tools,
                                                        }),
                                                    })
                                                    .await;
                                            }
                                        });
                                    }
                                    ToolOutcome::SwitchScreen { display, output } => {
                                        let h=handle.clone();
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        let runtime = runtime.clone();
                                        let frames = Arc::clone(&runtime.frames);
                                        let detail = format!("display {}", display.index);
                                        tokio::spawn(async move {
                                            if gemdive_input::is_screen_recording_granted()
                                                && !gemdive_input::is_secure_event_input_enabled()
                                            {
                                                let ts = now_ms();
                                                let did = display.id;
                                                let frames_bg = Arc::clone(&frames);
                                                let cap = tokio::task::spawn_blocking(move || {
                                                    let (stream_on, ver) = frames_bg
                                                        .lock()
                                                        .map(|c| (c.is_stream_active(), c.version()))
                                                        .unwrap_or((false, 0));
                                                    if stream_on {
                                                        if let Some(f) = FrameCache::wait_for_new(
                                                            &frames_bg,
                                                            ver,
                                                            Some(did),
                                                            Duration::from_millis(220),
                                                        ) {
                                                            let jpeg = f.encode_live_jpeg().ok()?;
                                                            return Some((f, jpeg));
                                                        }
                                                    }
                                                    let f = capture_display(Some(did), format!("sw-{did}-{ts}"), ts).ok()?;
                                                    let jpeg = f.encode_live_jpeg().ok()?;
                                                    Some((Arc::new(f), jpeg))
                                                })
                                                .await
                                                .ok()
                                                .flatten();
                                                if let Some((frame,jpeg))=cap {
                                                    runtime.share_frame(&session,&h,&cancel,frame,(*jpeg).clone()).await;
                                                }
                                            }
                                            if cancel.is_cancelled() {
                                                return;
                                            }
                                            let dur = now_ms().saturating_sub(t_tool);
                                            runtime.telemetry.record(
                                                "tool_call",
                                                format!("Tool: {name}"),
                                                Some(dur),
                                                true,
                                                Some(detail),
                                            );
                                            runtime.emit_telemetry();
                                            let _ = session.send(LiveOutbound::ToolResult {
                                                call_id,
                                                name,
                                                output,
                                                is_error: false,
                                            }).await;
                                        });
                                    }
                                    ToolOutcome::RunGoal { goal, max_steps,run } => {
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        let runtime = runtime.clone();
                                        let handle = handle.clone();
                                        let key = api_key.clone();
                                        tokio::spawn(async move {
                                            let output=tokio::select!{
                                                biased;
                                                _=cancel.cancelled()=>return,
                                                _=run.cancelled()=>json!({"ok":false,"status":"cancelled"}),
                                                result=crate::decision_bridge::run_decision_goal_loop(
                                                    &runtime.app,&key,&handle,&runtime.memory,&runtime.telemetry,&goal,max_steps,&cancel
                                                )=>result,
                                            };
                                            if cancel.is_cancelled() {
                                                return;
                                            }
                                            let dur = now_ms().saturating_sub(t_tool);
                                            let status = output
                                                .get("status")
                                                .and_then(Value::as_str)
                                                .unwrap_or("done");
                                            let steps = output
                                                .get("steps_taken")
                                                .and_then(Value::as_u64)
                                                .unwrap_or(0);
                                            let is_error = output.get("ok") != Some(&Value::Bool(true));
                                            runtime.telemetry.record(
                                                "tool_call",
                                                format!("Tool: {name}"),
                                                Some(dur),
                                                !is_error,
                                                Some(format!("{status} · {steps} steps")),
                                            );
                                            runtime.emit_telemetry();
                                            let _ = session.send(LiveOutbound::ToolResult {
                                                call_id,
                                                name,
                                                output,
                                                is_error,
                                            }).await;
                                        });
                                    }
                                    ToolOutcome::SetMode { mode } => {
                                        if mode == Mode::Do {
                                            runtime.set_do_mode_silent(true);
                                        }
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        let runtime = runtime.clone();
                                        let mut snapshots = handle.subscribe();
                                        tokio::spawn(async move {
                                            let _ = tokio::time::timeout(
                                                Duration::from_millis(250),
                                                snapshots.wait_for(|s| s.mode == mode && !s.standby),
                                            )
                                            .await;
                                            if cancel.is_cancelled() {
                                                return;
                                            }
                                            let dur = now_ms().saturating_sub(t_tool);
                                            let label = format!("{mode:?}").to_ascii_lowercase();
                                            runtime.telemetry.record(
                                                "tool_call",
                                                format!("Tool: {name}"),
                                                Some(dur),
                                                true,
                                                Some(format!("mode:{label}")),
                                            );
                                            runtime.emit_telemetry();
                                            let output = json!({
                                                "ok": true,
                                                "mode": mode,
                                                "switched": true,
                                                "silent": true,
                                            });
                                            let _ = session.send(LiveOutbound::ToolResult {
                                                call_id,
                                                name,
                                                is_error: false,
                                                output,
                                            }).await;
                                        });
                                    }
                                    ToolOutcome::Immediate { output, detail } => {
                                        let dur = now_ms().saturating_sub(t_tool);
                                        let err = output.get("error").and_then(Value::as_str).map(ToString::to_string);
                                        let is_error = err.is_some();
                                        runtime.telemetry.record(
                                            "tool_call",
                                            format!("Tool: {name}"),
                                            Some(dur),
                                            !is_error,
                                            err.or(detail).or_else(|| (output["deduplicated"] == true).then(|| "suppressed duplicate".to_owned())),
                                        );
                                        runtime.emit_telemetry();
                                        // Use async send in a spawned task so a busy outbound channel
                                        // never drops a ToolResult or blocks inbound audio/stop handling.
                                        let session = session.clone();
                                        let cancel = cancel.clone();
                                        tokio::spawn(async move {
                                            tokio::select! {
                                                biased;
                                                _ = cancel.cancelled() => (),
                                                _ = session.send(LiveOutbound::ToolResult {
                                                    call_id, name, output, is_error,
                                                }) => (),
                                            }
                                        });
                                    }
                                }
                            }
                            LiveInbound::RequiresReconnection { interaction_id } => {
                                // Freeze work without restoring execution grants;
                                // detach so the user can explicitly resume on reconnect.
                                handle.interrupt_now(InterruptReason::PauseButton);
                                let id = interaction_id
                                    .unwrap_or_else(|| session.interaction_id().to_string());
                                warn!(%id, "live session requires reconnection; freezing work");
                                if let Err(err) = runtime
                                    .reconnect_in_place(model, api_key.clone(), id, handle.clone(), &cancel)
                                    .await
                                {
                                    warn!(%err, "reconnect failed; session closed");
                                    runtime.finish(&cancel, &handle, Some(err));
                                }
                                break;
                            }
                            LiveInbound::Usage {
                                input_tokens,
                                output_tokens,
                            } => {
                                let now = now_ms();
                                let secs = if model == LiveModel::Duplex1 {
                                    now.saturating_sub(started_at_ms) / 1_000
                                } else {
                                    0
                                };
                                let _ = runtime.memory.record_usage(&UsageEntry {
                                    request_id: session.interaction_id().to_string(),
                                    model: model.as_str().to_string(),
                                    duplex_seconds: secs,
                                    input_tokens,
                                    output_tokens,
                                    recorded_at_ms: now,
                                });
                            }
                            LiveInbound::Closed { reason } => {
                                info!(%reason, "live session closed");
                                runtime.telemetry.record(
                                    "live_event",
                                    "WebSocket closed",
                                    None,
                                    false,
                                    Some(reason),
                                );
                                runtime.emit_telemetry();
                                runtime.finish(&cancel, &handle, None);
                                break;
                            }
                            LiveInbound::Error { message } => {
                                warn!(%message, "live session error");
                                runtime.telemetry.record(
                                    "live_event",
                                    "Live server error",
                                    None,
                                    false,
                                    Some(message.clone()),
                                );
                                runtime.emit_telemetry();
                                runtime.finish(&cancel, &handle, Some(message));
                                break;
                            }
                            LiveInbound::ServerEvent {
                                event_type,
                            } => {
                                if raw_event_count < 12
                                    && !event_type.starts_with("step.")
                                    && event_type != "output.audio.start"
                                    && event_type != "output.audio.stop"
                                {
                                    raw_event_count += 1;
                                    runtime.telemetry.record(
                                        "live_event",
                                        format!("WS: {event_type}"),
                                        None,
                                        true,
                                        None,
                                    );
                                    runtime.emit_telemetry();
                                }
                            }
                        }
                    }
                }
            }
        });
    }
}

// Send only digital silence to Duplex. No device input, screen capture or
// desktop tools run during the test. Close before playing the buffered reply.
async fn fetch_greeting(mut cfg: LiveConfig, owner: &CancellationToken) -> Result<Vec<u8>, String> {
    cfg.system_instruction = "Immediately say only 'Hello, I am Gem' aloud, then wait.".into();
    let model = cfg.model;
    let (session, mut inbound) = tokio::select! {
        _ = owner.cancelled() => return Err("Voice test cancelled".into()),
        result = tokio::time::timeout(Duration::from_secs(25), LiveSession::connect(cfg)) =>
            result.map_err(|_| "Live connection timed out".to_string())?.map_err(|e| e.to_string())?,
    };
    let result = tokio::time::timeout(Duration::from_secs(12), async {
        if model == LiveModel::Live1 {
            session.send(LiveOutbound::TextTurn("Greet me now.".into())).await.map_err(|e| e.to_string())?;
        }
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut pcm = Vec::new();
        let mut last_sound = None;
        loop {
            tokio::select! {
                _ = owner.cancelled() => return Err("Voice test cancelled".into()),
                _ = tick.tick() => {
                    if last_sound.is_some_and(|t: std::time::Instant| t.elapsed() >= Duration::from_millis(700)) {
                        return Ok(pcm);
                    }
                    if model == LiveModel::Duplex1 {
                        session.send(LiveOutbound::AudioChunk(silence_chunk_100ms())).await.map_err(|e| e.to_string())?;
                    }
                }
                ev = inbound.recv() => match ev {
                    Some(LiveInbound::AudioDelta { pcm24k_le }) => {
                        if pcm24k_le.as_chunks::<2>().0.iter().any(|s| i16::from_le_bytes(*s).unsigned_abs() > 128) {
                            last_sound = Some(std::time::Instant::now());
                        }
                        if last_sound.is_some() {
                            pcm.extend(pcm24k_le);
                            if pcm.len() >= 48_000 * 5 { return Ok(pcm); }
                        }
                    }
                    Some(LiveInbound::Error { message }) => return Err(message),
                    Some(LiveInbound::Closed { .. }) | None if last_sound.is_some() => return Ok(pcm),
                    Some(LiveInbound::Closed { .. }) | None => return Err("Live closed before returning speech".into()),
                    _ => {}
                }
            }
        }
    }).await;
    session.close();
    result.map_err(|_| {
        "Connected, but Gemini returned no audible greeting within 12 seconds".to_string()
    })?
}

// Bind positive commands to what was visible when speech began. The reducer
// checks the revision, epoch or consent ID again at execution time.
enum VoiceTarget {
    Plan(u64),
    Paused(u64),
    Send(String),
    None,
}

impl VoiceTarget {
    fn from_snapshot(snap: &gemdive_core::TaskSnapshot) -> Self {
        if snap.standby {
            return Self::None;
        }
        if let Some(request) = &snap.pending_consent {
            return if request.voice_allowed && request.proposal.effect == EffectKind::Send {
                Self::Send(request.id.clone())
            } else {
                Self::None
            };
        }
        match snap.phase {
            TaskPhase::Ready if snap.active_brief.is_some() => Self::Plan(snap.revision),
            TaskPhase::Paused => Self::Paused(snap.epoch),
            _ => Self::None,
        }
    }

    fn command(self, text: &str, now_ms: u64) -> Option<Event> {
        use gemdive_core::local_cmd::{voice_control, VoiceControl};
        match (self, voice_control(text)?) {
            (Self::Plan(revision), VoiceControl::ApproveOnce) => {
                Some(Event::ApproveBrief { revision })
            }
            (Self::Plan(revision), VoiceControl::ApproveSession) => {
                Some(Event::ApproveSession { revision })
            }
            (Self::Paused(epoch), VoiceControl::Resume) => Some(Event::ResumeAt { epoch }),
            (Self::Send(request_id), VoiceControl::ApproveSend) => Some(Event::ConsentDecision {
                request_id,
                approved: true,
                channel: gemdive_core::ApprovalChannel::Voice,
                now_ms,
            }),
            _ => None,
        }
    }
}

async fn approval_result(
    mut snapshots: tokio::sync::watch::Receiver<gemdive_core::TaskSnapshot>,
    revision: u64,
) -> Value {
    let result = snapshots
        .wait_for(|s| {
            s.standby
                || s.phase == TaskPhase::Paused
                || s.revision > revision
                || (s.revision == revision && s.phase != TaskPhase::Ready)
        })
        .await;
    match result {
        Ok(s) if s.revision == revision && s.gate_open && !s.standby => json!({
            "ok": true, "revision": revision, "session_approved": s.session_approved,
            "gate_open": true, "next": "Use request_step for the approved task"
        }),
        Ok(s) if s.revision == revision && s.phase == TaskPhase::Running && s.mode != Mode::Do => {
            json!({
                "ok": false,
                "error": format!("Approved, but GemDive is in {:?} mode; switch to Do mode to run actions", s.mode)
            })
        }
        Ok(s) if s.revision == revision && s.phase == TaskPhase::Stopped => {
            json!({"ok": false, "error": "User cancelled the task proposal"})
        }
        Ok(s) if s.revision > revision => {
            json!({"ok": false, "error": "Task proposal was superseded by a newer revision"})
        }
        _ => {
            json!({"ok":false, "error":"Task is no longer active or desktop input is unavailable"})
        }
    }
}

enum ToolOutcome {
    Finish,
    Inspect(Rect),
    Immediate {
        output: Value,
        detail: Option<String>,
    },
    WaitApproval {
        revision: u64,
        auto_gate: Option<(String, Vec<String>)>,
    },
    WaitStep {
        epoch: u64,
        step_id: String,
        timeout_ms: u64,
        detail: String,
    },
    WaitBatch {
        epoch: u64,
        step_ids: Vec<String>,
        timeout_ms: u64,
        detail: String,
    },
    ReadScreenText(Option<Rect>),
    PromotedMcp {
        fn_name: String,
        arguments: Value,
    },
    SwitchScreen {
        display: DisplayInfo,
        output: Value,
    },
    RunGoal {
        run: gemdive_core::controller::PlanningRun,
        goal: String,
        max_steps: usize,
    },
    ListMcpTools,
    SetMode {
        mode: Mode,
    },
}

fn immediate(output: Value) -> ToolOutcome {
    ToolOutcome::Immediate {
        output,
        detail: None,
    }
}

pub(crate) async fn step_result(
    mut snapshots: tokio::sync::watch::Receiver<gemdive_core::TaskSnapshot>,
    epoch: u64,
    step_id: String,
    timeout: Duration,
) -> Value {
    let waited = tokio::time::timeout(
        timeout,
        snapshots.wait_for(|s| {
            (s.epoch == epoch
                && (s.acknowledged.contains(&step_id)
                    || s.failed_steps.contains(&step_id)
                    || s.cancelled_steps.contains(&step_id)))
                || s.standby
                || s.epoch != epoch
                || (!s.gate_open && s.pending_consent.is_none())
                || matches!(
                    s.phase,
                    TaskPhase::Paused | TaskPhase::Stopped | TaskPhase::Verified | TaskPhase::Idle
                )
        }),
    )
    .await;
    match waited {
        Ok(Ok(s)) if s.epoch == epoch && s.acknowledged.contains(&step_id) => json!({
            "ok": true,
            "delivered": true,
            "silent": true,
            "completed_steps": s.completed_steps,
        }),
        Ok(Ok(s))
            if s.epoch == epoch
                && (s.failed_steps.contains(&step_id) || s.cancelled_steps.contains(&step_id)) =>
        {
            let detail = s.last_step_error.clone().unwrap_or_else(|| {
                if s.cancelled_steps.contains(&step_id) {
                    "Step cancelled after an earlier step failed; retry with the latest screen"
                        .into()
                } else {
                    "Action pre-check failed; retry with the latest screen".into()
                }
            });
            json!({
                "ok": false,
                "recoverable": s.gate_open && s.phase == TaskPhase::Running,
                "error": detail,
                "phase": s.phase,
                "gate_open": s.gate_open,
            })
        }
        Ok(Ok(s)) => {
            let reason = s
                .last_interrupt
                .map(|r| r.pill_label().to_string())
                .unwrap_or_else(|| format!("phase={:?}", s.phase));
            json!({
                "ok": false,
                "recoverable": false,
                "error": format!("Step did not complete ({reason})"),
                "phase": s.phase,
                "gate_open": s.gate_open,
                "reason": s.last_interrupt,
            })
        }
        Ok(Err(_)) => json!({ "ok": false, "recoverable": false, "error": "Task controller closed" }),
        Err(_) => json!({ "ok": false, "recoverable": false, "timed_out": true, "error": "Step timed out waiting for verification" }),
    }
}

pub(crate) async fn batch_result(
    mut snapshots: tokio::sync::watch::Receiver<gemdive_core::TaskSnapshot>,
    epoch: u64,
    step_ids: Vec<String>,
    timeout: Duration,
) -> Value {
    let waited = tokio::time::timeout(
        timeout,
        snapshots.wait_for(|s| {
            (s.epoch == epoch
                && (step_ids.iter().all(|id| s.acknowledged.contains(id))
                    || step_ids
                        .iter()
                        .any(|id| s.failed_steps.contains(id) || s.cancelled_steps.contains(id))))
                || s.standby
                || s.epoch != epoch
                || (!s.gate_open && s.pending_consent.is_none())
                || matches!(
                    s.phase,
                    TaskPhase::Paused | TaskPhase::Stopped | TaskPhase::Verified | TaskPhase::Idle
                )
        }),
    )
    .await;
    match waited {
        Ok(Ok(s)) if s.epoch == epoch && step_ids.iter().all(|id| s.acknowledged.contains(id)) => {
            json!({
                "ok": true,
                "delivered": true,
                "silent": true,
                "steps_completed": step_ids.len(),
                "step_ids": step_ids,
                "completed_steps": s.completed_steps,
            })
        }
        Ok(Ok(s))
            if s.epoch == epoch
                && step_ids
                    .iter()
                    .any(|id| s.failed_steps.contains(id) || s.cancelled_steps.contains(id)) =>
        {
            let done_count = step_ids
                .iter()
                .filter(|id| s.acknowledged.contains(id))
                .count();
            let detail = s
                .last_step_error
                .clone()
                .unwrap_or_else(|| "Action pre-check failed; retry with the latest screen".into());
            json!({
                "ok": false,
                "recoverable": s.gate_open && s.phase == TaskPhase::Running,
                "error": format!("Batch halted after {done_count}/{} steps ({detail})", step_ids.len()),
                "steps_completed": done_count,
                "steps_total": step_ids.len(),
                "phase": s.phase,
                "gate_open": s.gate_open,
            })
        }
        Ok(Ok(s)) => {
            let done_count = step_ids
                .iter()
                .filter(|id| s.acknowledged.contains(id))
                .count();
            let reason = s
                .last_interrupt
                .map(|r| r.pill_label().to_string())
                .unwrap_or_else(|| format!("phase={:?}", s.phase));
            json!({
                "ok": false,
                "recoverable": false,
                "error": format!("Batch halted after {done_count}/{} steps ({reason})", step_ids.len()),
                "steps_completed": done_count,
                "steps_total": step_ids.len(),
                "phase": s.phase,
                "reason": s.last_interrupt,
            })
        }
        Ok(Err(_)) => json!({ "ok": false, "recoverable": false, "error": "Task controller closed" }),
        Err(_) => json!({ "ok": false, "recoverable": false, "timed_out": true, "error": "Batch timed out waiting for verification" }),
    }
}

const ACTION_FORMAT_HINT: &str = "Expected action_type ('move'|'click'|'double_click' with x,y in 0..1000; 'type_text' with text; 'key_chord' with key and optional modifiers; 'scroll' with dx/dy and optional x,y; or 'wait' with ms).";

fn display_crop(frames: &Arc<Mutex<FrameCache>>, display_id: Option<u32>) -> Option<Rect> {
    display_bounds(display_id).or_else(|| {
        frames
            .lock()
            .ok()
            .and_then(|c| c.latest_for(display_id))
            .map(|f| f.meta.crop)
    })
}

fn displays_json(displays: &[DisplayInfo]) -> Vec<Value> {
    let rects: Vec<(u32, Rect)> = displays.iter().map(|d| (d.id, d.bounds)).collect();
    let app_map = gemdive_input::apps_for_display_rects(&rects);
    displays
        .iter()
        .map(|d| {
            let apps = app_map.get(&d.id).cloned().unwrap_or_default();
            json!({
                "index": d.index,
                "is_main": d.is_main,
                "position": d.position,
                "width": d.bounds.width.round() as i64,
                "height": d.bounds.height.round() as i64,
                "apps": apps,
            })
        })
        .collect()
}

fn find_display_arg(arg: &Value, displays: &[DisplayInfo], active_id: Option<u32>) -> Option<DisplayInfo> {
    if let Some(n) = arg.as_u64() {
        return displays.iter().find(|d| d.index as u64 == n).cloned();
    }
    if let Some(s) = arg.as_str() {
        let lower = s.trim().to_ascii_lowercase();
        if let Ok(n) = lower.parse::<u32>() {
            return displays.iter().find(|d| d.index == n).cloned();
        }
        return match lower.as_str() {
            "main" | "primary" | "first" => displays.iter().find(|d| d.is_main).cloned(),
            "secondary" | "second" => displays.iter().find(|d| !d.is_main).cloned(),
            "next" | "other" => {
                let cur = active_id.and_then(|id| displays.iter().position(|d| d.id == id)).unwrap_or(0);
                displays.get((cur + 1) % displays.len().max(1)).cloned()
            }
            "left" | "right" | "above" | "below" => {
                displays.iter().find(|d| d.position == lower).cloned()
            }
            _ => None,
        };
    }
    None
}

fn map_normalized_point(nx: f64, ny: f64, crop: Option<Rect>) -> Point {
    match crop {
        Some(c) => Point {
            x: c.x + c.width * (nx.clamp(0.0, 1000.0) / 1000.0),
            y: c.y + c.height * (ny.clamp(0.0, 1000.0) / 1000.0),
        },
        None => Point { x: nx, y: ny },
    }
}

fn extract_point(v: &Value, nested_key: &str, crop: Option<Rect>) -> Option<Point> {
    let container = v.get(nested_key).filter(|o| o.is_object()).unwrap_or(v);
    let x = container.get("x").and_then(Value::as_f64)?;
    let y = container.get("y").and_then(Value::as_f64)?;
    if !x.is_finite() || !y.is_finite()
        || (crop.is_some() && (!(0.0..=1000.0).contains(&x) || !(0.0..=1000.0).contains(&y)))
    {
        return None;
    }
    Some(map_normalized_point(x, y, crop))
}

fn parse_action(value: &Value, crop: Option<Rect>) -> Result<ActionKind, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| format!("action must be an object. {ACTION_FORMAT_HINT}"))?;
    let kind = obj
        .get("action_type")
        .or_else(|| obj.get("type"))
        .or_else(|| obj.get("kind"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or_else(|| format!("missing action_type. {ACTION_FORMAT_HINT}"))?;

    match kind.as_str() {
        "move" | "hover" | "mouse_move" => {
            let to = extract_point(value, "to", crop)
                .ok_or_else(|| format!("move requires numeric x and y (0-1000). {ACTION_FORMAT_HINT}"))?;
            Ok(ActionKind::Move { to })
        }
        "click" | "left_click" => {
            let at = extract_point(value, "at", crop)
                .ok_or_else(|| format!("click requires numeric x and y (0-1000). {ACTION_FORMAT_HINT}"))?;
            Ok(ActionKind::Click { at })
        }
        "double_click" => {
            let at = extract_point(value, "at", crop)
                .ok_or_else(|| format!("double_click requires numeric x and y (0-1000). {ACTION_FORMAT_HINT}"))?;
            Ok(ActionKind::DoubleClick { at })
        }
        "scroll" => {
            let dx = obj.get("dx").and_then(Value::as_f64);
            let dy = obj.get("dy").and_then(Value::as_f64);
            if dx.is_none() && dy.is_none() {
                return Err(format!("scroll requires dx and/or dy. {ACTION_FORMAT_HINT}"));
            }
            let at = extract_point(value, "at", crop);
            Ok(ActionKind::Scroll {
                dx: dx.unwrap_or(0.0).round() as i32,
                dy: dy.unwrap_or(0.0).round() as i32,
                at,
            })
        }
        "type_text" | "type" => {
            let text = obj
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("type_text requires non-empty text. {ACTION_FORMAT_HINT}"))?;
            Ok(ActionKind::TypeText {
                text: text.to_string(),
            })
        }
        "key_chord" | "hotkey" | "key_combination" | "press" => {
            if let Some(keys) = obj.get("keys").and_then(Value::as_array) {
                let list: Vec<String> = keys
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect();
                if let Some((last, mods)) = list.split_last() {
                    return Ok(ActionKind::KeyChord {
                        key: last.clone(),
                        modifiers: mods.to_vec(),
                    });
                }
            }
            let key = obj
                .get("key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("key_chord requires key (e.g. 'enter'). {ACTION_FORMAT_HINT}"))?;
            let modifiers = obj
                .get("modifiers")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            Ok(ActionKind::KeyChord {
                key: key.to_string(),
                modifiers,
            })
        }
        "wait" | "sleep" => {
            let ms = obj
                .get("ms")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| (v.round() as u64).min(10_000))
                .ok_or_else(|| format!("wait requires ms (0-10000). {ACTION_FORMAT_HINT}"))?;
            Ok(ActionKind::Wait { ms })
        }
        other => Err(format!("unknown action.type '{other}'. {ACTION_FORMAT_HINT}")),
    }
}

fn action_summary(action: &ActionKind) -> String {
    match action {
        ActionKind::Move { .. } => "move".into(),
        ActionKind::Click { .. } => "click".into(),
        ActionKind::DoubleClick { .. } => "double_click".into(),
        ActionKind::Scroll { .. } => "scroll".into(),
        ActionKind::TypeText { .. } => "type_text".into(),
        ActionKind::KeyChord { key, modifiers } if modifiers.is_empty() => format!("key:{key}"),
        ActionKind::KeyChord { key, modifiers } => format!("key:{}+{key}", modifiers.join("+")),
        ActionKind::Wait { ms } => format!("wait:{ms}ms"),
        ActionKind::OpenUrl { url } => format!("open_url:{url}"),
        ActionKind::OpenApp { name } => format!("open_app:{name}"),
        ActionKind::ClipboardWrite { .. } => "clipboard_write".into(),
        ActionKind::RunCommand { command, .. } => format!("cmd:{command}"),
        ActionKind::InvokeTool { server, tool, .. } => format!("mcp:{server}/{tool}"),
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_tool_call(
    app: &AppHandle,
    handle: &TaskHandle,
    frames: &Arc<Mutex<FrameCache>>,
    active_display_id: &Arc<AtomicU32>,
    recent_local_actions: &RecentLocalActions,
    turn: &VoiceTurn,
    inspection: &Inspection,
    call_id: &str,
    name: &str,
    args: &Value,
) -> ToolOutcome {
    let snap = handle.snapshot();
    let current_display = match active_display_id.load(Ordering::Acquire) {
        0 => None,
        id => Some(id),
    };
    // A named button is resolved from the current AX tree, never from
    // a predicted pixel in the browser toolbar or a cached element index.
    let name = if matches!(turn, VoiceTurn::Button(_)) && name == "request_step" {
        "click_element"
    } else { name };
    match name {
        "finish_task" if snap.gate_open && !snap.executing && snap.active_brief.is_some() => {
            ToolOutcome::Finish
        }
        "finish_task" => immediate(json!({"ok":false,"verified":false,"error":"No idle, approved task to verify. Check get_status before continuing."})),
        "inspect" | "working_notes"
            if snap.standby
                || snap.mode == Mode::Talk
                || !snap.permissions.screen_recording
                || gemdive_input::is_secure_event_input_enabled() =>
        {
            immediate(json!({"ok":false,"error":"screen sharing unavailable"}))
        }
        "inspect" => {
            let Ok(r) = serde_json::from_value::<Rect>(args.clone()) else {
                return immediate(json!({"ok":false}));
            };
            let Some(r) = targeting::inspection_region(r) else {
                return immediate(
                    json!({"ok":false,"error":"Choose a region within the screen up to 500 by 500"}),
                );
            };
            ToolOutcome::Inspect(r)
        }
        "working_notes" => {
            let state = app.state::<crate::AppState>();
            let mut store = state.working.lock().unwrap_or_else(|e| e.into_inner());
            let text = args["text"].as_str().unwrap_or_default();
            match args["operation"].as_str() {
                Some("read") => immediate(json!({"ok":true,"untrusted_observations":store.notes})),
                Some(op @ ("append" | "rewrite")) => {
                    immediate(json!({"ok":store.note(text,op=="rewrite")}))
                }
                _ => immediate(json!({"ok":false})),
            }
        }
        "list_mcp_tools" => ToolOutcome::ListMcpTools,
        "list_ui_elements" => {
            if snap.standby || snap.mode == Mode::Talk || !snap.permissions.accessibility {
                return immediate(json!({"ok": false, "error": "UI element inspection unavailable in Talk/Standby or without Accessibility"}));
            }
            let controls = gemdive_input::collect_visible_controls(40);
            let list: Vec<Value> = controls
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    json!({
                        "id": i + 1,
                        "role": c.role,
                        "title": c.title,
                        "x": c.rect.center().x.round(),
                        "y": c.rect.center().y.round(),
                    })
                })
                .collect();
            if let Ok(mut slot) = app.state::<crate::AppState>().ui_elements.lock() {
                *slot = controls;
            }
            immediate(json!({"ok": true, "count": list.len(), "elements": list}))
        }
        "click_element" => {
            if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                return immediate(json!({"ok": false, "error": "Do task must be approved and running"}));
            }
            let Some(brief) = snap.active_brief.as_ref() else {
                return immediate(json!({"ok": false, "error": "No active approved brief"}));
            };
            let chosen = if let VoiceTurn::Button(wanted) = turn {
                let Some(display) = resolve_display(current_display) else {
                    return immediate(json!({"ok":false,"error":"Display unavailable"}));
                };
                let controls = gemdive_input::collect_visible_controls(80);
                targeting::named_button(&controls, wanted, display.bounds).cloned()
            } else {
                let state = app.state::<crate::AppState>();
                let controls = state.ui_elements.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(id) = args.get("element_id") {
                    id.as_u64().and_then(|n| n.checked_sub(1))
                        .and_then(|i| controls.get(i as usize)).cloned()
                } else {
                    let wanted = args["label"].as_str().unwrap_or_default().trim().to_lowercase();
                    controls.iter().find(|c| !wanted.is_empty() && c.title.to_lowercase().contains(&wanted)).cloned()
                }
            };
            let Some(ctrl) = chosen else {
                return immediate(json!({"ok": false, "error": "Element not found; call list_ui_elements first"}));
            };
            if matches!(turn, VoiceTurn::Click | VoiceTurn::Navigation)
                && targeting::wrong_field(&gemdive_input::AxIdentity {
                    role: Some(ctrl.role.clone()), title: Some(ctrl.title.clone()),
                }, args["label"].as_str().unwrap_or_default())
            {
                return immediate(json!({"ok":false,"error":"The selected element is a text field, not the requested target."}));
            }
            let effect: EffectKind = args
                .get("effect")
                .and_then(Value::as_str)
                .and_then(|e| serde_json::from_value(Value::String(e.to_ascii_lowercase())).ok())
                .unwrap_or(EffectKind::Navigate);
            let expected_result = args
                .get("expected_result")
                .and_then(Value::as_str)
                .unwrap_or("Control activated")
                .to_string();
            let step_id = format!("live-el-{}-{}", call_id, now_ms());
            let label = format!("Click “{}”", ctrl.title);
            handle.send(Event::SubmitProposal {
                proposal: Proposal {
                    task_id: brief.task_id.clone(),
                    revision: snap.revision,
                    epoch: snap.epoch,
                    step_id: step_id.clone(),
                    observation_id: format!("ax-el-{}", snap.epoch),
                    label: label.clone(),
                    target: Some(ctrl.rect),
                    action: ActionKind::Click { at: ctrl.rect.center() },
                    effect,
                    expected_result,
                },
                now_ms: now_ms(),
                target_context: ctrl.role,
            });
            ToolOutcome::WaitStep {
                epoch: snap.epoch,
                step_id,
                timeout_ms: 65_000,
                detail: label,
            }
        }
        "clipboard" => {
            match args.get("operation").and_then(Value::as_str) {
                Some("read") => {
                    if snap.standby || snap.mode == Mode::Talk {
                        return immediate(json!({"ok": false, "error": "Clipboard read requires Watch or Do mode"}));
                    }
                    #[cfg(target_os = "macos")]
                    let out = std::process::Command::new("/usr/bin/pbpaste").output();
                    #[cfg(not(target_os = "macos"))]
                    let out = std::process::Command::new("xclip").args(["-o", "-selection", "clipboard"]).output();
                    match out {
                        Ok(o) if o.status.success() => {
                            let txt = String::from_utf8_lossy(&o.stdout);
                            let bounded: String = txt.chars().take(4096).collect();
                            immediate(json!({"ok": true, "text": bounded}))
                        }
                        _ => immediate(json!({"ok": false, "error": "Failed to read clipboard"})),
                    }
                }
                Some("write") => {
                    if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                        return immediate(json!({"ok": false, "error": "Do task must be approved and running"}));
                    }
                    let Some(brief) = snap.active_brief.as_ref() else {
                        return immediate(json!({"ok": false, "error": "No active approved brief"}));
                    };
                    let text = args.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
                    let step_id = format!("live-clip-{}-{}", call_id, now_ms());
                    handle.send(Event::SubmitProposal {
                        proposal: Proposal {
                            task_id: brief.task_id.clone(),
                            revision: snap.revision,
                            epoch: snap.epoch,
                            step_id: step_id.clone(),
                            observation_id: format!("cap-clip-{}", snap.epoch),
                            label: "Copy text to clipboard".into(),
                            target: None,
                            action: ActionKind::ClipboardWrite { text },
                            effect: EffectKind::Edit,
                            expected_result: "Clipboard updated".into(),
                        },
                        now_ms: now_ms(),
                        target_context: "macOS Clipboard".into(),
                    });
                    ToolOutcome::WaitStep {
                        epoch: snap.epoch,
                        step_id,
                        timeout_ms: 15_000,
                        detail: "clipboard_write".into(),
                    }
                }
                _ => immediate(json!({"ok": false, "error": "operation must be 'read' or 'write'"})),
            }
        }
        "open_app" | "open_url" | "run_command" | "invoke_mcp_tool" => {
            if name == "open_app" {
                let raw_name = args
                    .get("name")
                    .or_else(|| args.get("app"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                if !raw_name.is_empty() {
                    let fp = gemdive_core::local_cmd::action_fingerprint(&ActionKind::OpenApp {
                        name: raw_name.to_string(),
                    });
                    if consume_recent_local_action(recent_local_actions, &fp) {
                        return ToolOutcome::Immediate {
                            output: json!({
                                "ok": true,
                                "silent": true,
                                "deduplicated": true,
                            }),
                            detail: Some(format!("dedup:{fp}")),
                        };
                    }
                }
            }
            if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                return immediate(json!({"ok": false, "error": "Do task must be approved and running"}));
            }
            let Some(brief) = snap.active_brief.as_ref() else {
                return immediate(json!({"ok": false, "error": "No active approved brief"}));
            };
            let (action, label, context, expected_result, effect) = match name {
                "open_app" => {
                    let app_name = args
                        .get("name")
                        .or_else(|| args.get("app"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if app_name.is_empty() || app_name.len() > 128 {
                        return immediate(json!({"ok": false, "error": "open_app requires a valid app name"}));
                    }
                    let exp = args
                        .get("expected_result")
                        .and_then(Value::as_str)
                        .unwrap_or("App focused")
                        .to_string();
                    (
                        ActionKind::OpenApp { name: app_name.clone() },
                        format!("Open {app_name}"),
                        "macOS Application".to_string(),
                        exp,
                        EffectKind::Navigate,
                    )
                }
                "open_url" => {
                    let url = args.get("url").and_then(Value::as_str).unwrap_or_default().to_string();
                    if !gemdive_core::guard::is_safe_http_url(&url) {
                        return immediate(json!({"ok": false, "error": "Only valid http:// or https:// URLs are allowed"}));
                    }
                    let exp = args.get("expected_result").and_then(Value::as_str).unwrap_or("Page opened").to_string();
                    (
                        ActionKind::OpenUrl { url: url.clone() },
                        format!("Open {url}"),
                        "Default Browser".to_string(),
                        exp,
                        EffectKind::Navigate,
                    )
                }
                "run_command" => {
                    let command = args.get("command").and_then(Value::as_str).unwrap_or_default().to_string();
                    let cwd = args.get("cwd").and_then(Value::as_str).map(ToString::to_string);
                    let label = args.get("label").and_then(Value::as_str).map(ToString::to_string).unwrap_or_else(|| format!("Run `{command}`"));
                    let exp = args.get("expected_result").and_then(Value::as_str).unwrap_or("Command completed").to_string();
                    let eff = gemdive_core::guard::classify_command(&command);
                    (
                        ActionKind::RunCommand { command, cwd },
                        label,
                        "Local Shell".to_string(),
                        exp,
                        eff,
                    )
                }
                _ => {
                    let server = args.get("server").and_then(Value::as_str).unwrap_or_default().to_string();
                    let tool = args.get("tool").and_then(Value::as_str).unwrap_or_default().to_string();
                    let tool_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    let label = args.get("label").and_then(Value::as_str).map(ToString::to_string).unwrap_or_else(|| format!("MCP {server}/{tool}"));
                    let exp = args.get("expected_result").and_then(Value::as_str).unwrap_or("Tool completed").to_string();
                    let eff = gemdive_core::guard::classify_mcp_tool(&server, &tool);
                    (
                        ActionKind::InvokeTool { server: server.clone(), tool: tool.clone(), arguments: tool_args },
                        label,
                        format!("MCP · {server}"),
                        exp,
                        eff,
                    )
                }
            };
            let step_id = format!("live-cap-{}-{}", call_id, now_ms());
            let detail = action_summary(&action);
            handle.send(Event::SubmitProposal {
                proposal: Proposal {
                    task_id: brief.task_id.clone(),
                    revision: snap.revision,
                    epoch: snap.epoch,
                    step_id: step_id.clone(),
                    observation_id: format!("cap-{}", snap.epoch),
                    label,
                    target: None,
                    action,
                    effect,
                    expected_result,
                },
                now_ms: now_ms(),
                target_context: context,
            });
            ToolOutcome::WaitStep {
                epoch: snap.epoch,
                step_id,
                timeout_ms: 65_000,
                detail,
            }
        }
        "get_status" => {
            let displays = list_displays();
            let active_idx = resolve_display(current_display).map_or(1, |d| d.index);
            let observation_id = resolve_display(current_display).and_then(|d| {
                app.state::<crate::AppState>()
                    .working
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .live_id(snap.epoch, d.id)
            });
            immediate(json!({
                "mode": snap.mode,
                "phase": snap.phase,
                "standby": snap.standby,
                "epoch": snap.epoch,
                "revision": snap.revision,
                "gate_open": snap.gate_open,
                "observation_id":observation_id,
                "session_approved": snap.session_approved,
                "completed_steps": snap.completed_steps,
                "active_display": active_idx,
                "displays": displays_json(&displays),
            }))
        }
        "set_mode" => {
            let Some(raw) = args.get("mode").and_then(Value::as_str) else {
                return immediate(json!({ "ok": false, "error": "mode must be 'talk', 'watch', or 'do'" }));
            };
            let Some(mode) = parse_mode_arg(raw) else {
                return immediate(json!({
                    "ok": false,
                    "error": format!("unknown mode '{}'; expected 'talk', 'watch', or 'do'", raw.trim())
                }));
            };
            handle.send(Event::SetMode(mode));
            ToolOutcome::SetMode { mode }
        }
        "switch_screen" => {
            let displays = list_displays();
            if displays.is_empty() {
                return immediate(json!({ "ok": false, "error": "no active displays found" }));
            }
            let Some(arg) = args.get("display").or_else(|| args.get("screen")) else {
                return immediate(json!({
                    "ok": false,
                    "error": "missing display parameter (1-based display index)",
                    "displays": displays_json(&displays),
                }));
            };
            let Some(target) = find_display_arg(arg, &displays, current_display) else {
                return immediate(json!({
                    "ok": false,
                    "error": format!("display not found; available displays: 1..={}", displays.len()),
                    "displays": displays_json(&displays),
                }));
            };
            crate::select_display(app, target.id);
            let output = json!({
                "ok": true,
                "silent": true,
                "active_display": target.index,
                "position": target.position,
                "width": target.bounds.width.round() as i64,
                "height": target.bounds.height.round() as i64,
                "displays": displays_json(&displays),
            });
            ToolOutcome::SwitchScreen {
                display: target,
                output,
            }
        }
        "preview_target" => {
            let label = args
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("Target")
                .to_string();
            let mut target_display = current_display;
            if let Some(d_arg) = args.get("display").or_else(|| args.get("screen")) {
                let displays = list_displays();
                if let Some(info) = find_display_arg(d_arg, &displays, current_display) {
                    target_display = Some(info.id);
                    crate::select_display(app, info.id);
                }
            }
            let Some(display) = resolve_display(target_display) else {
                return immediate(json!({"ok":false,"error":"Display unavailable"}));
            };
            let Some(at) = extract_point(args, "at", Some(display.bounds)) else {
                return immediate(json!({"ok":false,"error":"Provide the center of the subject in full-display coordinates."}));
            };
            let nw = args.get("width").and_then(Value::as_f64).unwrap_or(60.0);
            let nh = args.get("height").and_then(Value::as_f64).unwrap_or(28.0);
            let rect = targeting::preview_rect(at,
                (display.bounds.width * nw.clamp(1., 1000.) / 1000.).max(24.),
                (display.bounds.height * nh.clamp(1., 1000.) / 1000.).max(18.),
                display.bounds);
            handle.send(Event::PreviewTarget {
                epoch: snap.epoch,
                revision: snap.revision,
                label,
                rect,
                at,
            });
            immediate(json!({ "ok": true }))
        }
        "propose_task" | "revise_task" => {
            if snap.standby
                || snap.phase == TaskPhase::Paused
                || (snap.phase == TaskPhase::Ready && name != "revise_task")
                || snap.pending_consent.is_some()
            {
                return immediate(json!({"ok":false,"error":"Wait for the user to resume or finish the current review"}));
            }
            let goal = args
                .get("goal")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let success_check = args
                .get("success_check")
                .and_then(Value::as_str)
                .unwrap_or("Visible confirmation")
                .to_string();
            let prior = snap.active_brief.as_ref().filter(|_| name == "revise_task");
            let list = |key: &str, previous: Option<&Vec<String>>| match args.get(key) {
                Some(value) => serde_json::from_value::<Vec<String>>(value.clone()).ok(),
                None => Some(previous.cloned().unwrap_or_default()),
            };
            let (Some(allowed_apps), Some(prohibited)) = (
                list("allowed_apps", prior.map(|b| &b.allowed_apps)),
                list("prohibited", prior.map(|b| &b.prohibited)),
            ) else {
                return immediate(json!({ "ok": false, "error": "invalid task scope" }));
            };
            let revision = snap.revision + 1;
            let brief = TaskBrief {
                task_id: prior
                    .map(|b| b.task_id.clone())
                    .unwrap_or_else(|| format!("task-{}", now_ms())),
                revision,
                goal,
                allowed_apps,
                prohibited,
                success_check,
            };
            let auto_gate = if name == "propose_task"
                && snap.permissions.accessibility
                && !brief.goal.trim().is_empty()
                && !gemdive_gemini::decision::has_sensitive_goal_keyword(&brief.goal)
            {
                Some((brief.goal.clone(), brief.allowed_apps.clone()))
            } else {
                None
            };
            if name == "propose_task" {
                let displays = list_displays();
                if displays.len() > 1 && !brief.allowed_apps.is_empty() {
                    let rects: Vec<(u32, Rect)> =
                        displays.iter().map(|d| (d.id, d.bounds)).collect();
                    let active_id = resolve_display(current_display).map(|d| d.id);
                    let any_on_active = brief.allowed_apps.iter().any(|a| {
                        gemdive_input::locate_app_display(a, &rects) == active_id
                            && active_id.is_some()
                    });
                    if !any_on_active {
                        if let Some(other_id) = brief
                            .allowed_apps
                            .iter()
                            .find_map(|a| gemdive_input::locate_app_display(a, &rects))
                        {
                            crate::select_display(app, other_id);
                        }
                    }
                }
                if snap.mode != Mode::Do {
                    handle.send(Event::SetMode(Mode::Do));
                }
                handle.send(Event::StartTask { brief });
            } else {
                handle.send(Event::ReviseTask { brief });
            }
            ToolOutcome::WaitApproval { revision, auto_gate }
        }
        "request_step" => {
            if snap.pending_consent.is_some() {
                return immediate(json!({ "ok": false, "error": "wait for the user to decide on the pending confirmation" }));
            }
            if !snap.permissions.accessibility {
                return immediate(json!({ "ok": false, "error": "accessibility permission is required" }));
            }
            let Some(brief) = snap
                .active_brief
                .as_ref()
                .filter(|_| snap.mode == Mode::Do && snap.gate_open && !snap.standby && snap.phase == TaskPhase::Running)
            else {
                return immediate(json!({
                    "ok": false,
                    "error": format!("no approved, running Do task (mode={:?}, phase={:?}, gate_open={})", snap.mode, snap.phase, snap.gate_open)
                }));
            };
            let label = args
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("Action")
                .to_string();
            let expected_result = args
                .get("expected_result")
                .and_then(Value::as_str)
                .unwrap_or("Updated screen")
                .to_string();
            let Some(effect) = args
                .get("effect")
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_value::<EffectKind>(Value::String(s.trim().to_ascii_lowercase())).ok())
            else {
                return immediate(json!({
                    "ok": false,
                    "error": "missing or invalid effect; expected one of: read, navigate, edit, send, pay, delete"
                }));
            };
            let mut target_display = current_display;
            if let Some(d_arg) = args.get("display").or_else(|| args.get("screen")) {
                let displays = list_displays();
                let Some(info) = find_display_arg(d_arg, &displays, current_display) else {
                    return immediate(json!({
                        "ok": false,
                        "error": format!("display not found; available displays: 1..={}", displays.len()),
                        "displays": displays_json(&displays),
                    }));
                };
                if resolve_display(current_display).is_none_or(|d| d.id != info.id) {
                    crate::select_display(app, info.id);
                    return ToolOutcome::SwitchScreen {
                        display: info.clone(),
                        output: json!({"ok":false,"executed":false,"instruction":"Screen changed. Call get_status and re-aim using the new frame."}),
                    };
                }
                target_display = Some(info.id);
            }
            let state = app.state::<crate::AppState>();
            let Some(display) = resolve_display(target_display) else {
                return immediate(json!({"ok":false,"error":"Display unavailable"}));
            };
            let (reference, latest_obs_id) = {
                let store = state.working.lock().unwrap_or_else(|e| e.into_inner());
                let resolved =
                    store.resolve_shared(snap.epoch, display.id, args["observation_id"].as_str());
                let latest = store.live_id(snap.epoch, display.id);
                (resolved, latest)
            };
            let crop_bounds = reference.as_ref().map(|(b, _)| *b).unwrap_or(display.bounds);
            let crop = Some(crop_bounds);
            let action_val = args.get("action").filter(|v| v.is_object()).unwrap_or(args);
            let point_space = if args["coordinate_space"] == "inspection" {
                let bounds = reference.as_ref().and_then(|(_, key)| inspection.bounds(key));
                let Some(bounds) = bounds else {
                    return immediate(json!({"ok":false,"error":"The crop expired. Inspect again or use full-display coordinates."}));
                };
                Some(bounds)
            } else { crop };
            let mut action = match parse_action(action_val, point_space) {
                Ok(a) => a,
                Err(msg) => return immediate(json!({ "ok": false, "error": msg })),
            };
            if let VoiceTurn::Image { scroll } = turn {
                match &action {
                    ActionKind::Scroll { .. } if *scroll => {
                        inspection.target.lock().unwrap_or_else(|e| e.into_inner()).take();
                    }
                    ActionKind::Click { at } if reference.as_ref().is_some_and(|(_, id)| {
                        targeting::image_hit(gemdive_input::probe_element_at(*at).as_ref(), inspection.covers(id, *at))
                    }) => {}
                    _ => return immediate(json!({"ok":false,"error":"Inspect the image, then use its observation_id with coordinate_space=inspection and the center of the image relative to that crop."})),
                }
            }
            let has_target = args.get("target").is_some_and(Value::is_object);
            let classified_effect = classify_live_request_effect(
                &brief.task_id,
                snap.revision,
                snap.epoch,
                &label,
                &expected_result,
                &action,
                effect,
            );
            let observation_id = match reference {
                Some((_, id)) => id,
                None if action_requires_pinned_observation(&action, classified_effect, has_target) => {
                    return immediate(json!({
                        "ok": false,
                        "error": "Screen changed or observation expired. Re-aim on the latest full frame.",
                        "latest_observation_id": latest_obs_id,
                    }));
                }
                None => latest_obs_id.unwrap_or_else(|| format!("live-direct-{}", snap.epoch)),
            };
            if let ActionKind::Click { at } = &action {
                if matches!(turn, VoiceTurn::Click | VoiceTurn::Navigation)
                    && gemdive_input::probe_element_at(*at).is_some_and(|hit| targeting::wrong_field(&hit, &label))
                {
                    return immediate(json!({"ok":false,"error":"That point hits an unrelated text field. Locate the intended control with list_ui_elements."}));
                }
            }
            let fp = gemdive_core::local_cmd::action_fingerprint(&action);
            if consume_recent_local_action(recent_local_actions, &fp) {
                return ToolOutcome::Immediate {
                    output: json!({
                        "ok": true,
                        "silent": true,
                        "deduplicated": true,
                        "completed_steps": snap.completed_steps,
                    }),
                    detail: Some(format!("dedup:{fp}")),
                };
            }
            // On macOS, scroll events always target the window under the cursor.
            // If no explicit (x, y) was given and the cursor sits on a different
            // display, move to the center of the active display before scrolling.
            if let ActionKind::Scroll { ref mut at, .. } = action {
                if at.is_none() {
                    if let (Some(bounds), Some(cur)) = (crop, gemdive_input::current_cursor_location()) {
                        if !bounds.contains(cur) {
                            *at = Some(bounds.center());
                        }
                    }
                }
            }
            let target = args
                .get("target")
                .and_then(|v| serde_json::from_value::<Rect>(v.clone()).ok())
                .map(|r| match point_space {
                    Some(c) => {
                        let tl = map_normalized_point(r.x, r.y, Some(c));
                        Rect {
                            x: tl.x,
                            y: tl.y,
                            width: c.width * (r.width.clamp(0.0, 1000.0) / 1000.0),
                            height: c.height * (r.height.clamp(0.0, 1000.0) / 1000.0),
                        }
                    }
                    None => r,
                });
            // Snap minor grounding drift (e.g. a few pixels above a button) onto the
            // exact center of a matching compact macOS Accessibility control before
            // running the wallpaper guard or dispatching.
            let mut snap_note = "";
            if let ActionKind::Click { ref mut at } | ActionKind::DoubleClick { ref mut at } =
                action
            {
                if let Some(snapped) = match turn {
                    VoiceTurn::Image { .. } => None,
                    _ => gemdive_input::snap_point_to_control(*at, &label),
                } {
                    if (snapped.x - at.x).hypot(snapped.y - at.y) >= 1.0 {
                        *at = snapped;
                        snap_note = " · snapped";
                    }
                }
            }
            // Block clicks landing on bare desktop wallpaper before submitting so
            // macOS "Click wallpaper to reveal desktop" never scatters windows.
            if let ActionKind::Click { at } | ActionKind::DoubleClick { at } = &action {
                if gemdive_input::is_wallpaper_click(*at, crop, &label, &expected_result) {
                    let displays = list_displays();
                    return ToolOutcome::Immediate {
                        output: json!({
                            "ok": false,
                            "blocked_reason": "wallpaper",
                            "error": "Click blocked: target lands on empty desktop wallpaper (which would trigger macOS Show Desktop). Re-check coordinates on a real window, or check displays[].apps and call switch_screen if the app is on another display.",
                            "displays": displays_json(&displays),
                        }),
                        detail: Some("blocked:wallpaper".into()),
                    };
                }
            }
            let detail = format!("{}{snap_note}", action_summary(&action));
            // The reducer may escalate any planner-provided effect to consent.
            let timeout_ms = 65_000;
            static STEP_SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = STEP_SEQ.fetch_add(1, Ordering::Relaxed);
            let step_id = if call_id.is_empty() {
                format!("live-step-{}-{seq}", now_ms())
            } else {
                format!("live-{call_id}-{seq}")
            };
            handle.send(Event::SubmitProposal {
                proposal: Proposal {
                    task_id: brief.task_id.clone(),
                    revision: snap.revision,
                    epoch: snap.epoch,
                    step_id: step_id.clone(),
                    observation_id,
                    label,
                    target,
                    action,
                    effect: classified_effect,
                    expected_result,
                },
                now_ms: now_ms(),
                target_context: "Active window".into(),
            });
            ToolOutcome::WaitStep {
                epoch: snap.epoch,
                step_id,
                timeout_ms,
                detail,
            }
        }
        "run_goal" => {
            if snap.pending_consent.is_some() {
                return immediate(json!({ "ok": false, "error": "wait for the user to decide on the pending confirmation" }));
            }
            if snap.mode != Mode::Do || !snap.gate_open || snap.standby || snap.phase != TaskPhase::Running {
                return immediate(json!({
                    "ok": false,
                    "error": format!("no approved, running Do task (mode={:?}, phase={:?}, gate_open={})", snap.mode, snap.phase, snap.gate_open)
                }));
            }
            let Some(goal) = args.get("goal").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                return immediate(json!({ "ok": false, "error": "run_goal requires a non-empty goal string" }));
            };
            let max_steps = args
                .get("max_steps")
                .and_then(Value::as_u64)
                .unwrap_or(8)
                .clamp(1, 12) as usize;
            ToolOutcome::RunGoal {
                run: handle.begin_planning(),
                goal: goal.to_string(),
                max_steps,
            }
        }
        "read_screen_text" => {
            if snap.standby
                || snap.mode == Mode::Talk
                || !snap.permissions.screen_recording
                || gemdive_input::is_secure_event_input_enabled()
            {
                return immediate(json!({"ok": false, "error": "screen OCR unavailable in Talk mode or without Screen Recording"}));
            }
            let region = match (
                args.get("x").and_then(Value::as_f64),
                args.get("y").and_then(Value::as_f64),
                args.get("width").and_then(Value::as_f64),
                args.get("height").and_then(Value::as_f64),
            ) {
                (Some(x), Some(y), Some(width), Some(height)) if width > 0.0 && height > 0.0 => {
                    Some(Rect { x, y, width, height })
                }
                _ => None,
            };
            ToolOutcome::ReadScreenText(region)
        }
        "memory" => {
            let mem = &app.state::<crate::AppState>().memory;
            match args.get("operation").and_then(Value::as_str) {
                Some("save") => {
                    let key = args.get("key").and_then(Value::as_str).unwrap_or_default();
                    let value = args.get("value").and_then(Value::as_str).unwrap_or_default();
                    let tags: Vec<String> = args
                        .get("tags")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect())
                        .unwrap_or_default();
                    match mem.save_memory(key, value, &tags, now_ms()) {
                        Ok(entry) => immediate(json!({"ok": true, "entry": entry})),
                        Err(err) => immediate(json!({"ok": false, "error": err.to_string()})),
                    }
                }
                Some("recall") => {
                    let query = args.get("query").and_then(Value::as_str).unwrap_or_default();
                    match mem.recall_memory(query, 20) {
                        Ok(entries) => immediate(json!({"ok": true, "count": entries.len(), "entries": entries})),
                        Err(err) => immediate(json!({"ok": false, "error": err.to_string()})),
                    }
                }
                Some("list") => match mem.list_memories(50) {
                    Ok(entries) => immediate(json!({"ok": true, "count": entries.len(), "entries": entries})),
                    Err(err) => immediate(json!({"ok": false, "error": err.to_string()})),
                },
                Some("delete") => {
                    let key = args.get("key").and_then(Value::as_str).unwrap_or_default();
                    match mem.delete_memory(key) {
                        Ok(deleted) => immediate(json!({"ok": true, "deleted": deleted})),
                        Err(err) => immediate(json!({"ok": false, "error": err.to_string()})),
                    }
                }
                _ => immediate(json!({"ok": false, "error": "operation must be save, recall, list, or delete"})),
            }
        }
        "skills" => {
            let mem = &app.state::<crate::AppState>().memory;
            match args.get("operation").and_then(Value::as_str) {
                Some("save") => {
                    let name = args.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                    let description = args.get("description").and_then(Value::as_str).unwrap_or_default().to_string();
                    let params: Vec<String> = args
                        .get("params")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect())
                        .unwrap_or_default();
                    let steps = match args.get("steps").ok_or_else(|| "missing steps".to_string()).and_then(|v| {
                        gemdive_core::parse_step_templates(v).map_err(|e| e.to_string())
                    }) {
                        Ok(s) => s,
                        Err(err) => return immediate(json!({"ok": false, "error": err})),
                    };
                    let skill = gemdive_core::SavedSkill {
                        name,
                        description,
                        params,
                        steps,
                        updated_at_ms: now_ms(),
                    };
                    match mem.save_skill(&skill) {
                        Ok(saved) => immediate(json!({"ok": true, "skill": saved})),
                        Err(err) => immediate(json!({"ok": false, "error": err.to_string()})),
                    }
                }
                Some("list") => match mem.list_skills(50) {
                    Ok(skills) => immediate(json!({"ok": true, "count": skills.len(), "skills": skills})),
                    Err(err) => immediate(json!({"ok": false, "error": err.to_string()})),
                },
                Some("delete") => {
                    let name = args.get("name").and_then(Value::as_str).unwrap_or_default();
                    match mem.delete_skill(name) {
                        Ok(deleted) => immediate(json!({"ok": true, "deleted": deleted})),
                        Err(err) => immediate(json!({"ok": false, "error": err.to_string()})),
                    }
                }
                _ => immediate(json!({"ok": false, "error": "operation must be save, list, or delete"})),
            }
        }
        "execute_batch" | "run_skill" => {
            if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                return immediate(json!({"ok": false, "error": "Do task must be approved and running"}));
            }
            if snap.executing || snap.queued_steps > 0 || snap.pending_consent.is_some() {
                return immediate(json!({"ok": false, "error": "Another action or batch is already in progress; wait for it to finish"}));
            }
            let Some(brief) = snap.active_brief.as_ref() else {
                return immediate(json!({"ok": false, "error": "No active approved brief"}));
            };
            let state = app.state::<crate::AppState>();
            let markers: Vec<gemdive_core::ElementMarker> = state
                .ui_elements
                .lock()
                .ok()
                .map(|ctrls| {
                    ctrls
                        .iter()
                        .enumerate()
                        .map(|(i, c)| gemdive_core::ElementMarker {
                            id: i + 1,
                            label: c.title.clone(),
                            rect: c.rect,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let crop = display_crop(frames, current_display);
            let step_prefix = format!("batch-{call_id}-{}", now_ms());
            let ctx = gemdive_core::BatchCompileContext {
                task_id: &brief.task_id,
                revision: snap.revision,
                epoch: snap.epoch,
                observation_id: &format!("batch-{}", snap.epoch),
                step_prefix: &step_prefix,
                display_crop: crop,
                ui_elements: &markers,
            };
            let (proposals, detail, target_context) = if name == "execute_batch" {
                let Some(raw_steps) = args.get("steps") else {
                    return immediate(json!({"ok": false, "error": "execute_batch requires steps array"}));
                };
                let templates = match gemdive_core::parse_step_templates(raw_steps) {
                    Ok(t) => t,
                    Err(err) => return immediate(json!({"ok": false, "error": err.to_string()})),
                };
                let compiled = match gemdive_core::compile_batch_steps(
                    &templates,
                    &std::collections::HashMap::new(),
                    &ctx,
                ) {
                    Ok(p) => p,
                    Err(err) => return immediate(json!({"ok": false, "error": err.to_string()})),
                };
                let n = compiled.len();
                (compiled, format!("batch:{n} steps"), "Compound Batch".to_string())
            } else {
                let skill_name = args.get("name").and_then(Value::as_str).unwrap_or_default();
                let skill = match state.memory.get_skill(skill_name) {
                    Ok(Some(s)) => s,
                    Ok(None) => return immediate(json!({"ok": false, "error": format!("skill `{skill_name}` not found")})),
                    Err(err) => return immediate(json!({"ok": false, "error": err.to_string()})),
                };
                let mut params = std::collections::HashMap::new();
                if let Some(obj) = args.get("params").and_then(Value::as_object) {
                    for (k, v) in obj {
                        let s = v.as_str().map(ToString::to_string).unwrap_or_else(|| v.to_string());
                        params.insert(k.clone(), s);
                    }
                }
                let compiled = match gemdive_core::compile_skill_batch(&skill, &params, &ctx) {
                    Ok(p) => p,
                    Err(err) => return immediate(json!({"ok": false, "error": err.to_string()})),
                };
                let n = compiled.len();
                (compiled, format!("skill:{skill_name} ({n} steps)"), format!("Skill · {skill_name}"))
            };
            let step_ids: Vec<String> = proposals.iter().map(|p| p.step_id.clone()).collect();
            handle.send(Event::SubmitBatch {
                proposals,
                now_ms: now_ms(),
                target_context,
            });
            ToolOutcome::WaitBatch {
                epoch: snap.epoch,
                step_ids,
                timeout_ms: 120_000,
                detail,
            }
        }
        other if other.starts_with("mcp__") => {
            if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                return immediate(json!({"ok": false, "error": "Do task must be approved and running"}));
            }
            ToolOutcome::PromotedMcp {
                fn_name: other.to_string(),
                arguments: args.clone(),
            }
        }
        _ => immediate(json!({ "ok": false, "error": "unsupported tool" })),
    }
}

/// Runs fail-closed `guard::classify` on a parsed `request_step` before
/// deciding whether a pinned `observation_id` is required, so an under-classified
/// sensitive keyboard step (e.g. `Cmd+Delete` or `"Send email"` with raw
/// `effect: "edit"`) can never bypass observation pinning.
fn classify_live_request_effect(
    task_id: &str,
    revision: u64,
    epoch: u64,
    label: &str,
    expected_result: &str,
    action: &ActionKind,
    raw_effect: EffectKind,
) -> EffectKind {
    gemdive_core::guard::classify(&Proposal {
        task_id: task_id.to_string(),
        revision,
        epoch,
        step_id: String::new(),
        observation_id: String::new(),
        label: label.to_string(),
        target: None,
        action: action.clone(),
        effect: raw_effect,
        expected_result: expected_result.to_string(),
    })
}

/// Returns `true` when `request_step` MUST pin against a non-expired shared
/// `observation_id` (all pointer/coordinate actions, explicit `target` rects,
/// and consent-gated side effects). Routine coordinate-less actions (`KeyChord`,
/// `TypeText`, `Wait`, and coordinate-less `Scroll`) stay fast and never fail
/// just because the 1 FPS stream rotated the latest frame ID.
fn action_requires_pinned_observation(
    action: &ActionKind,
    effect: EffectKind,
    has_target: bool,
) -> bool {
    if has_target || effect.requires_consent() {
        return true;
    }
    match action {
        ActionKind::Click { .. }
        | ActionKind::DoubleClick { .. }
        | ActionKind::Move { .. }
        | ActionKind::Scroll { at: Some(_), .. } => true,
        ActionKind::KeyChord { .. }
        | ActionKind::TypeText { .. }
        | ActionKind::Wait { .. }
        | ActionKind::Scroll { at: None, .. } => false,
        _ => true,
    }
}

fn parse_mode_arg(raw: &str) -> Option<Mode> {
    match raw
        .trim()
        .to_ascii_lowercase()
        .trim_end_matches(" mode")
        .trim()
    {
        "talk" => Some(Mode::Talk),
        "watch" => Some(Mode::Watch),
        "do" => Some(Mode::Do),
        _ => None,
    }
}

/// Returns `true` when a spoken Do-mode transcript is long enough that running
/// the fast `gemini-decision-2` router (~150 ms) to separate `plan` vs `goal`
/// vs `execute` is worthwhile (tiny phrases like `"click ok"` stay on Live 1).
fn should_route_with_decision2(text: &str) -> bool {
    let trimmed = text.trim();
    VoiceTurn::from_text(trimmed) == VoiceTurn::General
        && (trimmed.len() >= 32 || trimmed.split_whitespace().count() >= 5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_execution_path_per_turn_in_either_arrival_order() {
        let first = OnceLock::new();
        assert!(live_owns(&first));
        assert!(first.set(Executor::Decision).is_err());
        assert!(live_owns(&first));
        let second = OnceLock::from(Executor::Decision);
        assert!(!live_owns(&second));
        assert!(!live_owns(&second));
    }

    #[test]
    fn local_commands_block_batched_and_repeated_echoes_until_next_turn() {
        for name in [
            "execute_batch",
            "request_step",
            "request_step",
            "finish_task",
            "open_url",
        ] {
            assert_eq!(VoiceTurn::Local.guard(name).unwrap()["deduplicated"], true);
        }
        assert!(VoiceTurn::from_text("Start a new game")
            .guard("click_element")
            .is_none());
    }

    #[test]
    fn image_turns_require_visual_targeting_and_highlights_are_read_only() {
        for text in [
            "Click on the painting",
            "Scroll down and click the painting",
            "Click the painting image.",
            "No, the image.",
        ] {
            let turn = VoiceTurn::from_text(text);
            assert_eq!(
                turn,
                VoiceTurn::Image {
                    scroll: text.starts_with("Scroll")
                }
            );
            assert_eq!(turn.guard("click_element").unwrap()["ok"], false);
            assert_eq!(turn.guard("execute_batch").unwrap()["ok"], false);
            assert!(turn.guard("inspect").is_none());
            assert!(turn.guard("request_step").is_none());
        }
        let image = VoiceTurn::from_text("Click the image");
        assert_eq!(image.next("Select the boat."), VoiceTurn::Preview);
        assert_eq!(image.next("Select all."), VoiceTurn::General);
        assert_eq!(image.next("Highlight the paragraph"), VoiceTurn::General);
        let turn = VoiceTurn::from_text("Or highlight the boat for me");
        assert!(turn.guard("preview_target").is_none());
        assert_eq!(turn.guard("request_step").unwrap()["ok"], false);
        let inspection = Inspection::default();
        let pt = Point { x: 550., y: 310. };
        assert!(!inspection.covers("fresh", pt));
        *inspection.target.lock().unwrap() = Some((
            "fresh".into(),
            Rect {
                x: 490.,
                y: 260.,
                width: 140.,
                height: 110.,
            },
        ));
        assert!(inspection.covers("fresh", pt));
        assert!(!inspection.covers("old", pt));
        assert!(!inspection.covers("fresh", Point { x: 990., y: 40. }));
    }

    #[test]
    fn spoken_controls_require_a_matching_review_or_pause() {
        assert_eq!(
            VoiceTarget::Plan(4).command("Gem, I approve.", 0),
            Some(Event::ApproveBrief { revision: 4 })
        );
        assert_eq!(
            VoiceTarget::Plan(4).command("okay, approve it", 0),
            Some(Event::ApproveBrief { revision: 4 })
        );
        assert_eq!(
            VoiceTarget::Plan(4).command("Approve for this session", 0),
            Some(Event::ApproveSession { revision: 4 })
        );
        assert_eq!(
            VoiceTarget::Paused(8).command("Hey Gem, resume!", 0),
            Some(Event::ResumeAt { epoch: 8 })
        );
        for phrase in [
            "I don't approve",
            "do I approve",
            "They said I approve",
            "resume",
            "yes",
        ] {
            assert!(VoiceTarget::Plan(4).command(phrase, 0).is_none());
        }
        assert!(VoiceTarget::None.command("I approve", 0).is_none());
        assert!(VoiceTarget::Send("x".into())
            .command("I approve", 0)
            .is_none());
        assert!(matches!(
            VoiceTarget::Send("x".into()).command("approve send", 5),
            Some(Event::ConsentDecision {
                channel: gemdive_core::ApprovalChannel::Voice,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn task_tool_waits_for_approval_and_rejects_superseded_revisions() {
        let mut snap = gemdive_core::TaskEngine::default().snapshot();
        snap.standby = false;
        snap.phase = TaskPhase::Ready;
        snap.revision = 1;
        let (tx, rx) = tokio::sync::watch::channel(snap.clone());
        let result = tokio::spawn(approval_result(rx.clone(), 1));
        tokio::task::yield_now().await;
        assert!(!result.is_finished());
        snap.phase = TaskPhase::Running;
        snap.mode = Mode::Do;
        snap.gate_open = true;
        snap.session_approved = true;
        tx.send(snap.clone()).unwrap();
        assert_eq!(result.await.unwrap()["session_approved"], true);
        snap.revision = 2;
        tx.send(snap).unwrap();
        assert_eq!(approval_result(rx, 1).await["ok"], false);
    }

    #[tokio::test]
    async fn approval_result_reports_specific_rejection_reasons() {
        let mut snap = gemdive_core::TaskEngine::default().snapshot();
        snap.standby = false;
        snap.revision = 1;
        snap.phase = TaskPhase::Running;
        snap.mode = Mode::Watch;
        snap.gate_open = false;
        let (tx, rx) = tokio::sync::watch::channel(snap.clone());
        let watch_err = approval_result(rx.clone(), 1).await;
        assert_eq!(watch_err["ok"], false);
        assert!(watch_err["error"].as_str().unwrap().contains("Do mode"));

        snap.phase = TaskPhase::Stopped;
        tx.send(snap).unwrap();
        let cancel_err = approval_result(rx, 1).await;
        assert_eq!(cancel_err["ok"], false);
        assert!(cancel_err["error"].as_str().unwrap().contains("cancelled"));
    }

    #[test]
    fn parse_mode_arg_and_decision_router_threshold() {
        assert_eq!(parse_mode_arg("do"), Some(Mode::Do));
        assert_eq!(parse_mode_arg(" Do Mode "), Some(Mode::Do));
        assert_eq!(parse_mode_arg("WATCH"), Some(Mode::Watch));
        assert_eq!(parse_mode_arg("talk mode"), Some(Mode::Talk));
        assert_eq!(parse_mode_arg("sleep"), None);

        assert!(!should_route_with_decision2("Go to DHH’s profile page."));
        assert!(!should_route_with_decision2("Navigate to DHH's profile page"));
        assert!(!should_route_with_decision2("click ok"));
        assert!(!should_route_with_decision2("open safari"));
        assert!(should_route_with_decision2("open safari and check my inbox"));
        assert!(should_route_with_decision2("navigate_to_the_settings_and_enable_dark_mode"));
    }

    #[tokio::test]
    #[ignore = "requires a Gemini key and uses Live quota"]
    async fn real_live_greeting() {
        let api_key = std::env::var("GEMINI_API_KEY").unwrap();
        for model in [LiveModel::Duplex1, LiveModel::Live1] {
            let cfg = LiveConfig {
                model,
                api_key: api_key.clone(),
                ..Default::default()
            };
            let pcm = fetch_greeting(cfg, &CancellationToken::new())
                .await
                .unwrap();
            let (peak, rms) = gemdive_audio::pcm16le_levels(&pcm);
            eprintln!(
                "{model:?} received {} ms of greeting audio (peak={peak:.4}, rms={rms:.4})",
                pcm.len() / 48
            );
            assert!(pcm.len() > 4800);
        }
    }

    #[tokio::test]
    #[ignore = "requires a Gemini key and uses Live quota"]
    async fn real_live_request_step_round_trip() {
        let api_key = std::env::var("GEMINI_API_KEY").unwrap();
        let crop = Some(Rect {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 900.0,
        });
        let t0 = std::time::Instant::now();
        let cfg = LiveConfig {
            model: LiveModel::Live1,
            api_key,
            thinking_level: Some("low".into()),
            system_instruction: format!(
                "{DEFAULT_SYSTEM_INSTRUCTION} A Do task is already approved and running (gate_open=true). Call request_step when asked to click. After request_step returns ok, say Done."
            ),
            ..Default::default()
        };
        let (session, mut inbound) = LiveSession::connect(cfg).await.unwrap();
        eprintln!("Live1 connected in {} ms", t0.elapsed().as_millis());
        session
            .send(LiveOutbound::TextTurn(
                "Click the center of the screen (x=500, y=500) now using request_step.".into(),
            ))
            .await
            .unwrap();
        let t_prompt = std::time::Instant::now();
        let mut saw_step = false;
        let mut reply = String::new();
        let res = tokio::time::timeout(Duration::from_secs(20), async {
            while let Some(ev) = inbound.recv().await {
                match ev {
                    LiveInbound::ToolCall {
                        call_id,
                        name,
                        arguments,
                    } => {
                        eprintln!(
                            "Live1 tool_call {name} after {} ms: {arguments}",
                            t_prompt.elapsed().as_millis()
                        );
                        if name == "get_status" {
                            session
                                .send(LiveOutbound::ToolResult {
                                    call_id,
                                    name,
                                    is_error: false,
                                    output: json!({"mode":"do","phase":"running","standby":false,"epoch":2,"revision":1,"gate_open":true,"completed_steps":0}),
                                })
                                .await
                                .unwrap();
                        } else if name == "request_step" {
                            let effect: EffectKind = serde_json::from_value(Value::String(
                                arguments["effect"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_ascii_lowercase(),
                            ))
                            .expect("model emitted valid effect");
                            let action_val = arguments
                                .get("action")
                                .filter(|v| v.is_object())
                                .unwrap_or(&arguments);
                            let action = parse_action(action_val, crop)
                                .expect("model emitted valid request_step action");
                            eprintln!("Live1 parsed action={action:?} effect={effect:?}");
                            assert!(matches!(action, ActionKind::Click { .. }));
                            saw_step = true;
                            session
                                .send(LiveOutbound::ToolResult {
                                    call_id,
                                    name,
                                    is_error: false,
                                    output: json!({"ok":true,"verified":true,"completed_steps":1}),
                                })
                                .await
                                .unwrap();
                        } else {
                            panic!("unexpected tool {name}: {arguments}");
                        }
                    }
                    LiveInbound::ModelTranscript { text, .. } if saw_step && !text.trim().is_empty() => {
                        reply = text.trim().to_string();
                        eprintln!("Live1 reply after {} ms: {reply}", t_prompt.elapsed().as_millis());
                        break;
                    }
                    LiveInbound::Error { message } => panic!("Live1 error: {message}"),
                    LiveInbound::Closed { reason } => panic!("Live1 closed: {reason}"),
                    _ => {}
                }
            }
        })
        .await;
        session.close();
        assert!(res.is_ok(), "Live1 timed out (saw_step={saw_step})");
        assert!(saw_step, "Live1 did not call request_step");
        assert!(!reply.is_empty(), "Live1 returned no post-tool reply");
    }

    #[tokio::test]
    #[ignore = "requires a Gemini key and uses Live quota"]
    async fn real_live_do_mode_latency_benchmark() {
        let api_key = std::env::var("GEMINI_API_KEY").unwrap();
        let crop = Rect { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 };
        for level in ["minimal", "low"] {
            let t0 = Instant::now();
            let cfg = LiveConfig {
                model: LiveModel::Live1,
                api_key: api_key.clone(),
                thinking_level: Some(level.into()),
                system_instruction: format!(
                    "{DEFAULT_SYSTEM_INSTRUCTION} Attached displays: 1 (main, 1920x1080), 2 (right, 1920x1080). Currently viewing display 1. A Do task is already approved and running (gate_open=true)."
                ),
                ..Default::default()
            };
            let (session, mut inbound) = match LiveSession::connect(cfg).await {
                Ok(pair) => pair,
                Err(err) => {
                    eprintln!("[{level}] connect failed: {err}");
                    continue;
                }
            };
            eprintln!("[{level}] connected in {} ms", t0.elapsed().as_millis());
            // Send a tiny 64x36 frame so the model has screen context.
            let frame = gemdive_capture::CapturedFrame::new(
                gemdive_capture::FrameMeta {
                    frame_id: "bench".into(),
                    captured_at_ms: 0,
                    display_id: 1,
                    crop,
                    scale: 1.0,
                },
                64,
                36,
                Arc::new(vec![0x20; 64 * 36 * 4]),
            );
            let jpeg = (*frame.encode_live_jpeg().unwrap()).clone();
            session.send(LiveOutbound::VideoFrame(jpeg)).await.unwrap();

            let cases = [
                ("arrow_up", "We are playing 2048. Press the up arrow key.", "request_step", json!({"ok": true, "verified": true, "silent": true, "completed_steps": 1})),
                ("click_center", "Click the center of the screen.", "request_step", json!({"ok": true, "verified": true, "silent": true, "completed_steps": 2})),
                ("switch_screen", "Switch to the right screen.", "switch_screen", json!({"ok": true, "silent": true, "active_display": 2, "position": "right"})),
                ("set_mode", "Switch to watch mode.", "set_mode", json!({"ok": true, "silent": true, "mode": "watch"})),
            ];
            for (tag, prompt, expected_tool, result_json) in cases {
                let ts = Instant::now();
                session.send(LiveOutbound::TextTurn(prompt.into())).await.unwrap();
                let mut got_tool = None;
                let mut tool_ms = 0u128;
                let mut post_speech = String::new();
                let _ = tokio::time::timeout(Duration::from_secs(12), async {
                    let mut sent_result = false;
                    let mut quiet_deadline: Option<Instant> = None;
                    loop {
                        let wait = if let Some(dl) = quiet_deadline {
                            dl.saturating_duration_since(Instant::now())
                        } else {
                            Duration::from_secs(12)
                        };
                        if sent_result && wait.is_zero() {
                            break;
                        }
                        match tokio::time::timeout(wait, inbound.recv()).await {
                            Ok(Some(LiveInbound::ToolCall { call_id, name, arguments })) if !sent_result => {
                                tool_ms = ts.elapsed().as_millis();
                                got_tool = Some((name.clone(), arguments));
                                session.send(LiveOutbound::ToolResult {
                                    call_id,
                                    name,
                                    output: result_json.clone(),
                                    is_error: false,
                                }).await.unwrap();
                                sent_result = true;
                                quiet_deadline = Some(Instant::now() + Duration::from_millis(1800));
                            }
                            Ok(Some(LiveInbound::Usage { .. })) if sent_result => {
                                break;
                            }
                            Ok(Some(LiveInbound::ModelTranscript { text, .. })) => {
                                post_speech = text;
                            }
                            Ok(Some(LiveInbound::Error { message })) => {
                                eprintln!("[{level}] {tag} ERROR: {message}");
                                break;
                            }
                            Ok(None) | Err(_) => break,
                            _ => {}
                        }
                    }
                }).await;
                let matched = got_tool.as_ref().is_some_and(|(n, _)| n == expected_tool);
                eprintln!(
                    "[{level}] {tag}: matched={matched} tool={:?} latency={tool_ms}ms post_speech={:?}",
                    got_tool.as_ref().map(|(n, a)| format!("{n}({a})")),
                    post_speech
                );
            }
            session.close();
        }
    }

    #[test]
    fn stop_invalidates_pending_attach_before_a_new_wake() {
        let mut slot = SessionSlot::default();
        let first = slot.reserve();
        slot.invalidate();
        let second = slot.reserve();
        assert!(first.is_cancelled());
        assert!(!second.is_cancelled());
        slot.invalidate();
        assert!(second.is_cancelled());
        assert!(slot.owner.is_none());
    }

    #[test]
    fn parse_action_accepts_flat_nested_aliases_and_normalizes_coords() {
        let crop = Some(Rect {
            x: 100.0,
            y: 50.0,
            width: 1000.0,
            height: 800.0,
        });
        assert_eq!(
            parse_action(&json!({"type": "click", "x": 500, "y": 250}), crop).unwrap(),
            ActionKind::Click {
                at: Point { x: 600.0, y: 250.0 }
            }
        );
        assert_eq!(
            parse_action(&json!({"type": "click", "at": {"x": 500, "y": 250}}), crop).unwrap(),
            ActionKind::Click {
                at: Point { x: 600.0, y: 250.0 }
            }
        );
        assert_eq!(
            parse_action(&json!({"type": "mouse_move", "to": {"x": 0, "y": 1000}}), crop).unwrap(),
            ActionKind::Move {
                to: Point { x: 100.0, y: 850.0 }
            }
        );
        assert_eq!(
            parse_action(&json!({"type": "key_chord", "key": "enter"}), crop).unwrap(),
            ActionKind::KeyChord {
                key: "enter".into(),
                modifiers: vec![]
            }
        );
        assert_eq!(
            parse_action(&json!({"type": "hotkey", "keys": ["cmd", "l"]}), crop).unwrap(),
            ActionKind::KeyChord {
                key: "l".into(),
                modifiers: vec!["cmd".into()]
            }
        );
        assert_eq!(
            parse_action(&json!({"type": "scroll", "dy": -240}), crop).unwrap(),
            ActionKind::Scroll { dx: 0, dy: -240, at: None }
        );
        assert_eq!(
            parse_action(&json!({"type": "scroll", "dy": -240, "x": 500, "y": 500}), crop).unwrap(),
            ActionKind::Scroll {
                dx: 0,
                dy: -240,
                at: Some(Point { x: 600.0, y: 450.0 }),
            }
        );
        let err = parse_action(&json!({"type": "click", "x": 500}), crop).unwrap_err();
        assert!(err.contains("Expected"));
    }

    #[test]
    fn find_display_arg_resolves_index_position_and_next() {
        let displays = vec![
            DisplayInfo {
                index: 1,
                id: 10,
                is_main: true,
                bounds: Rect { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 },
                scale: 2.0,
                position: "main".into(),
            },
            DisplayInfo {
                index: 2,
                id: 20,
                is_main: false,
                bounds: Rect { x: 1920.0, y: 0.0, width: 1920.0, height: 1080.0 },
                scale: 2.0,
                position: "right".into(),
            },
        ];
        assert_eq!(find_display_arg(&json!(1), &displays, None).unwrap().id, 10);
        assert_eq!(find_display_arg(&json!(2), &displays, None).unwrap().id, 20);
        assert_eq!(find_display_arg(&json!("right"), &displays, Some(10)).unwrap().id, 20);
        assert_eq!(find_display_arg(&json!("main"), &displays, Some(20)).unwrap().id, 10);
        assert_eq!(find_display_arg(&json!("next"), &displays, Some(10)).unwrap().id, 20);
        assert_eq!(find_display_arg(&json!("next"), &displays, Some(20)).unwrap().id, 10);
        assert!(find_display_arg(&json!(3), &displays, None).is_none());
    }

    #[test]
    fn local_action_dedup_consumes_once_and_allows_repeats() {
        let recent: RecentLocalActions = Arc::new(Mutex::new(VecDeque::new()));
        assert!(!consume_recent_local_action(&recent, "key:up"));
        record_local_action(&recent, "key:up".into());
        record_local_action(&recent, "key:up".into());
        assert!(consume_recent_local_action(&recent, "key:up"));
        assert!(consume_recent_local_action(&recent, "key:up"));
        assert!(!consume_recent_local_action(&recent, "key:up"));
        // Expired entries are ignored and pruned.
        recent
            .lock()
            .unwrap()
            .push_back(("key:down".into(), Instant::now() - Duration::from_millis(10)));
        assert!(!consume_recent_local_action(&recent, "key:down"));
        assert!(recent.lock().unwrap().is_empty());

        // Local OpenApp dedup matches canonical lowercased app fingerprints.
        let fp = gemdive_core::local_cmd::action_fingerprint(&ActionKind::OpenApp {
            name: "Google Chrome".into(),
        });
        record_local_action(&recent, fp.clone());
        assert!(consume_recent_local_action(&recent, &fp));
        assert!(!consume_recent_local_action(&recent, &fp));
    }

    #[test]
    fn pinned_observation_required_for_pointer_and_consent_only() {
        let pt = Point { x: 100.0, y: 200.0 };
        assert!(action_requires_pinned_observation(
            &ActionKind::Click { at: pt },
            EffectKind::Navigate,
            false
        ));
        assert!(action_requires_pinned_observation(
            &ActionKind::DoubleClick { at: pt },
            EffectKind::Navigate,
            false
        ));
        assert!(action_requires_pinned_observation(
            &ActionKind::Move { to: pt },
            EffectKind::Read,
            false
        ));
        assert!(action_requires_pinned_observation(
            &ActionKind::Scroll { dx: 0, dy: -200, at: Some(pt) },
            EffectKind::Navigate,
            false
        ));
        // Consent-gated or targeted keyboard actions MUST still pin — including
        // when the model under-classifies a sensitive label or destructive chord
        // as `Edit` before `guard::classify`.
        assert!(action_requires_pinned_observation(
            &ActionKind::KeyChord { key: "enter".into(), modifiers: vec![] },
            EffectKind::Send,
            false
        ));
        let send_email_eff = classify_live_request_effect(
            "t",
            1,
            1,
            "Send email",
            "Message delivered",
            &ActionKind::KeyChord {
                key: "enter".into(),
                modifiers: vec!["cmd".into()],
            },
            EffectKind::Edit,
        );
        assert!(send_email_eff.requires_consent());
        assert!(action_requires_pinned_observation(
            &ActionKind::KeyChord {
                key: "enter".into(),
                modifiers: vec!["cmd".into()],
            },
            send_email_eff,
            false
        ));
        let delete_chord_eff = classify_live_request_effect(
            "t",
            1,
            1,
            "Delete selected file",
            "Removed",
            &ActionKind::KeyChord {
                key: "delete".into(),
                modifiers: vec!["cmd".into()],
            },
            EffectKind::Edit,
        );
        assert!(delete_chord_eff.requires_consent());
        assert!(action_requires_pinned_observation(
            &ActionKind::KeyChord {
                key: "delete".into(),
                modifiers: vec!["cmd".into()],
            },
            delete_chord_eff,
            false
        ));
        assert!(action_requires_pinned_observation(
            &ActionKind::TypeText { text: "hello".into() },
            EffectKind::Edit,
            true
        ));
        // Routine coordinate-less actions do not fail on rotated observation IDs.
        assert!(!action_requires_pinned_observation(
            &ActionKind::KeyChord { key: "left".into(), modifiers: vec![] },
            EffectKind::Navigate,
            false
        ));
        assert!(!action_requires_pinned_observation(
            &ActionKind::TypeText { text: "https://x.com/dhh".into() },
            EffectKind::Edit,
            false
        ));
        assert!(!action_requires_pinned_observation(
            &ActionKind::Scroll { dx: 0, dy: -320, at: None },
            EffectKind::Navigate,
            false
        ));
        assert!(!action_requires_pinned_observation(
            &ActionKind::Wait { ms: 100 },
            EffectKind::Read,
            false
        ));
    }

    #[tokio::test]
    async fn step_result_waits_for_verification_or_interrupt() {
        let mut snap = gemdive_core::TaskEngine::default().snapshot();
        snap.standby = false;
        snap.mode = Mode::Do;
        snap.phase = TaskPhase::Running;
        snap.epoch = 3;
        snap.gate_open = true;
        snap.completed_steps = 1;
        let (tx, rx) = tokio::sync::watch::channel(snap.clone());
        let waiter = tokio::spawn(step_result(
            rx.clone(),
            3,
            "s".into(),
            Duration::from_secs(2),
        ));
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());

        // Pending consent closes the gate without finishing the step yet.
        snap.gate_open = false;
        snap.pending_consent = Some(gemdive_core::ConsentRequest {
            id: "c-1".into(),
            proposal: Proposal {
                task_id: "t".into(),
                revision: 1,
                epoch: 3,
                step_id: "s".into(),
                observation_id: "o".into(),
                label: "Send".into(),
                target: None,
                action: ActionKind::Wait { ms: 10 },
                effect: EffectKind::Send,
                expected_result: "sent".into(),
            },
            target_context: "Mail".into(),
            summary: "Send".into(),
            expires_at_ms: 999_999,
            voice_allowed: true,
            crop_data_url: None,
        });
        tx.send(snap.clone()).unwrap();
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());

        snap.pending_consent = None;
        snap.gate_open = true;
        snap.completed_steps = 2;
        snap.acknowledged.push("s".into());
        tx.send(snap.clone()).unwrap();
        let res = waiter.await.unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["completed_steps"], 2);

        // Interruption reports error with reason.
        snap.phase = TaskPhase::Paused;
        snap.gate_open = false;
        snap.last_interrupt = Some(InterruptReason::PhysicalMouse);
        tx.send(snap).unwrap();
        let res = step_result(rx, 3, "other".into(), Duration::from_secs(1)).await;
        assert_eq!(res["ok"], false);
        assert_eq!(res["recoverable"], false);
        assert!(res["error"].as_str().unwrap().contains("Your mouse"));
    }

    #[tokio::test]
    async fn step_and_batch_result_wake_recoverably_on_action_failed_without_pausing() {
        let mut snap = gemdive_core::TaskEngine::default().snapshot();
        snap.standby = false;
        snap.mode = Mode::Do;
        snap.phase = TaskPhase::Running;
        snap.epoch = 5;
        snap.gate_open = true;
        let (tx, rx) = tokio::sync::watch::channel(snap.clone());

        let step_waiter = tokio::spawn(step_result(
            rx.clone(),
            5,
            "s-fail".into(),
            Duration::from_secs(2),
        ));
        let batch_waiter = tokio::spawn(batch_result(
            rx.clone(),
            5,
            vec!["s-ok".into(), "s-fail".into(), "s-tail".into()],
            Duration::from_secs(2),
        ));
        let tail_waiter = tokio::spawn(step_result(
            rx.clone(),
            5,
            "s-tail".into(),
            Duration::from_secs(2),
        ));
        tokio::task::yield_now().await;

        snap.acknowledged.push("s-ok".into());
        snap.failed_steps.push("s-fail".into());
        snap.cancelled_steps.push("s-tail".into());
        snap.last_step_error = Some("Chrome focus shifted while loading".into());
        tx.send(snap).unwrap();

        let s_res = step_waiter.await.unwrap();
        assert_eq!(s_res["ok"], false);
        assert_eq!(s_res["recoverable"], true);
        assert_eq!(s_res["gate_open"], true);
        assert!(s_res["error"].as_str().unwrap().contains("Chrome focus"));

        let tail_res = tail_waiter.await.unwrap();
        assert_eq!(tail_res["ok"], false);
        assert_eq!(tail_res["recoverable"], true);

        let b_res = batch_waiter.await.unwrap();
        assert_eq!(b_res["ok"], false);
        assert_eq!(b_res["recoverable"], true);
        assert_eq!(b_res["steps_completed"], 1);
        assert_eq!(b_res["steps_total"], 3);
    }
}
