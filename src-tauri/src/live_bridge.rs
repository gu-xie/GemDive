use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gemdive_audio::{silence_chunk_100ms, start_streams, PlaybackQueue};
use gemdive_capture::{capture_main_display, FrameCache, LiveFrameGate, LIVE_STREAM_INTERVAL_MS};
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
            thinking_level: "medium".into(),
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
    app: AppHandle,
    playback: PlaybackQueue,
    frames: Arc<Mutex<FrameCache>>,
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

struct ActiveSession {
    session: LiveSession,
    started_at_ms: u64,
    audio_stop: Option<std::sync::mpsc::SyncSender<()>>,
}

impl LiveRuntime {
    pub fn new(app: AppHandle, memory: MemoryStore, telemetry: Arc<TelemetryLog>) -> Self {
        Self {
            app,
            playback: PlaybackQueue::new(),
            frames: Arc::new(Mutex::new(FrameCache::new())),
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
                model: Some(active.session.model().as_str().to_string()),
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

    pub fn stop(&self) {
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.clear(&mut slot);
    }

    fn clear(&self, slot: &mut SessionSlot) {
        let prev = slot.invalidate();
        self.flush_audio();
        if let Some(active) = prev {
            active.session.close();
            if let Some(tx) = active.audio_stop {
                let _ = tx.send(());
            }
            self.record_elapsed(&active.session, active.started_at_ms);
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
        let should_greet = prefs.greet_on_connect && allow_greeting;
        let mut system_instruction = DEFAULT_SYSTEM_INSTRUCTION.to_string();
        if should_greet {
            system_instruction.push_str(" Immediately say only ‘Hi, I’m Gem.’ Then listen.");
        }
        if !prefs.system_prompt_extra.trim().is_empty() {
            system_instruction.push(' ');
            system_instruction.push_str(prefs.system_prompt_extra.trim());
        }

        let cfg = LiveConfig {
            model,
            api_key: api_key.clone(),
            system_instruction,
            voice: prefs.voice,
            language: prefs.language,
            thinking_level: Some(prefs.thinking_level),
            seed_context,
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
            self.playback.push_chime(true);
            let started_at_ms = now_ms();
            let audio_stop = self.spawn_audio_thread(session.clone(), cancel.clone());
            self.spawn_capture_loop(handle.clone(), session.clone(), cancel.clone());
            slot.active = Some(ActiveSession {
                session: session.clone(),
                started_at_ms,
                audio_stop,
            });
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
            session,
            started_at_ms,
            audio_stop,
        });
        info!(%interaction_id, "Gemini Live session reconnected (grants remain revoked)");
        Ok(())
    }

    /// Sends a typed user correction. On Duplex 1 (which does not support
    /// mid-session typed turns), pauses work and hands off to a seeded Live 1 session.
    pub async fn send_typed_turn(
        &self,
        text: String,
        api_key: String,
        handle: TaskHandle,
    ) -> Result<(), String> {
        let existing = {
            let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match slot.active.as_ref() {
                Some(a) if a.session.model() == LiveModel::Live1 => Ok(a.session.clone()),
                active => {
                    let handoff = active.is_some();
                    self.clear(&mut slot);
                    let owner = slot.reserve();
                    handle.send(Event::Wake);
                    Err((owner, handoff))
                }
            }
        };
        let session = match existing {
            Ok(session) => session,
            Err((owner, handoff)) => {
                let snap = handle.snapshot();
                if snap.phase == TaskPhase::Running {
                    handle.interrupt_now(InterruptReason::PauseButton);
                }
                let seed = handoff.then(|| format!(
                    "Handoff from Duplex 1 (mode={:?}, phase={:?}, rev={}, completed_steps={}). Continue assisting the user with their next typed message.",
                    snap.mode, snap.phase, snap.revision, snap.completed_steps
                ));
                self.connect_inner(LiveModel::Live1, api_key, handle, seed, false, owner)
                    .await?
            }
        };
        self.telemetry.mark_turn_start();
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
                    let streams = start_streams(mic_tx.clone(), playback.clone());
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
                            Some(chunk) => {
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

    fn spawn_capture_loop(
        &self,
        handle: TaskHandle,
        session: LiveSession,
        cancel: CancellationToken,
    ) {
        let frames = Arc::clone(&self.frames);
        tokio::spawn(async move {
            let mut gate = LiveFrameGate::new();
            let mut seq = 0u64;
            let mut tick = tokio::time::interval(Duration::from_millis(LIVE_STREAM_INTERVAL_MS));
            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    _ = tick.tick() => {
                        let snap = handle.snapshot();
                        let should_share = !snap.standby
                            && matches!(snap.mode, Mode::Watch | Mode::Do)
                            && snap.permissions.screen_recording
                            && !gemdive_input::is_secure_event_input_enabled();
                        if !should_share {
                            continue;
                        }
                        seq += 1;
                        let ts = now_ms();
                        let frame_id = format!("f-{seq}");
                        let captured = tokio::task::spawn_blocking(move || {
                            capture_main_display(frame_id, ts)
                        }).await;
                        if let Ok(Ok(frame)) = captured {
                            let current = handle.snapshot();
                            if cancel.is_cancelled() || current.standby || current.mode == Mode::Talk
                                || !current.permissions.screen_recording || gemdive_input::is_secure_event_input_enabled() {
                                continue;
                            }
                            let jpeg = gate.take_if_changed(&frame, ts);
                            if let Ok(mut cache) = frames.lock() {
                                cache.push(frame);
                            }
                            if let Ok(Some(bytes)) = jpeg {
                                session.try_send(LiveOutbound::VideoFrame(bytes));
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
            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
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
                                voice_target = Some(VoiceTarget::from_snapshot(&handle.snapshot()));
                            }
                            LiveInbound::UserTranscript { text, is_final } => {
                                let _slot = runtime.inner.lock().unwrap_or_else(|e| e.into_inner());
                                if cancel.is_cancelled() { break; }
                                voice_target.get_or_insert_with(|| VoiceTarget::from_snapshot(&handle.snapshot()));
                                handle.send(Event::SetTranscript(Some(format!("You: {text}"))));
                                if is_final {
                                    runtime.telemetry.mark_turn_start();
                                    let target = voice_target.take().unwrap_or(VoiceTarget::None);
                                    if let Some(LocalCommand::Interrupt(reason)) =
                                        gemdive_core::parse_local_command(&text)
                                    {
                                        handle.interrupt_now(reason);
                                    } else if let Some(event) = target.command(&text, now_ms()) {
                                        if let Event::ConsentDecision { now_ms, .. } = &event {
                                            runtime.app.state::<crate::AppState>().last_approved_ms.store(*now_ms, std::sync::atomic::Ordering::Release);
                                        }
                                        handle.send(event);
                                    }
                                }
                            }
                            LiveInbound::ModelTranscript { text, .. } => {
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
                                let out = {
                                    let _slot = runtime.inner.lock().unwrap_or_else(|e| e.into_inner());
                                    if cancel.is_cancelled() { break; }
                                    handle_tool_call(&handle, &name, &arguments)
                                };
                                let dur = now_ms().saturating_sub(t_tool);
                                let is_error = out.get("error").is_some();
                                runtime.telemetry.record(
                                    "tool_call",
                                    format!("Tool: {name}"),
                                    Some(dur),
                                    !is_error,
                                    None,
                                );
                                runtime.emit_telemetry();
                                if let Some(revision) = out["submitted_revision"].as_u64() {
                                    // Complete the tool call after approval, without blocking audio,
                                    // transcripts or spoken stop commands while the user reviews.
                                    let session = session.clone();
                                    let cancel = cancel.clone();
                                    let snapshots = handle.subscribe();
                                    tokio::spawn(async move {
                                        tokio::select! {
                                            biased;
                                            _ = cancel.cancelled() => (),
                                            output = approval_result(snapshots, revision) => {
                                                if !cancel.is_cancelled() {
                                                    let _ = session.send(LiveOutbound::ToolResult {
                                                        call_id, name, is_error: output.get("error").is_some(), output,
                                                    }).await;
                                                }
                                            }
                                        }
                                    });
                                } else {
                                    session.try_send(LiveOutbound::ToolResult {
                                        call_id, name, output: out, is_error,
                                    });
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
            TaskPhase::Ready if snap.mode == Mode::Do && snap.active_brief.is_some() => {
                Self::Plan(snap.revision)
            }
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
        _ => {
            json!({"ok":false, "error":"Task is no longer active or desktop input is unavailable"})
        }
    }
}

fn handle_tool_call(handle: &TaskHandle, name: &str, args: &Value) -> Value {
    let snap = handle.snapshot();
    match name {
        "get_status" => json!({
            "mode": snap.mode,
            "phase": snap.phase,
            "standby": snap.standby,
            "epoch": snap.epoch,
            "revision": snap.revision,
            "gate_open": snap.gate_open,
            "session_approved": snap.session_approved,
            "completed_steps": snap.completed_steps,
        }),
        "preview_target" => {
            let label = args
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("Target")
                .to_string();
            let x = args.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = args.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let w = args.get("width").and_then(Value::as_f64).unwrap_or(80.0);
            let h = args.get("height").and_then(Value::as_f64).unwrap_or(28.0);
            handle.send(Event::PreviewTarget {
                epoch: snap.epoch,
                revision: snap.revision,
                label,
                rect: Rect {
                    x: x - w / 2.0,
                    y: y - h / 2.0,
                    width: w,
                    height: h,
                },
                at: Point { x, y },
            });
            json!({ "ok": true })
        }
        "propose_task" | "revise_task" => {
            if snap.standby
                || snap.phase == TaskPhase::Paused
                || (snap.phase == TaskPhase::Ready && name != "revise_task")
                || snap.pending_consent.is_some()
            {
                return json!({"ok":false,"error":"Wait for the user to resume or finish the current review"});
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
                return json!({ "ok": false, "error": "invalid task scope" });
            };
            let brief = TaskBrief {
                task_id: prior
                    .map(|b| b.task_id.clone())
                    .unwrap_or_else(|| format!("task-{}", now_ms())),
                revision: snap.revision + 1,
                goal,
                allowed_apps,
                prohibited,
                success_check,
            };
            if name == "propose_task" {
                handle.send(Event::StartTask { brief });
            } else {
                handle.send(Event::ReviseTask { brief });
            }
            json!({ "ok": true, "submitted_revision": snap.revision + 1 })
        }
        "request_step" => {
            let Some(brief) = snap
                .active_brief
                .as_ref()
                .filter(|_| snap.gate_open && !snap.standby)
            else {
                return json!({ "ok": false, "error": "no approved, running Do task" });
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
                .and_then(|v| serde_json::from_value::<EffectKind>(v.clone()).ok())
            else {
                return json!({ "ok": false, "error": "missing or invalid action effect" });
            };
            let Some(action) = args
                .get("action")
                .and_then(|v| serde_json::from_value::<ActionKind>(v.clone()).ok())
            else {
                return json!({ "ok": false, "error": "invalid action payload" });
            };
            let target = args
                .get("target")
                .and_then(|v| serde_json::from_value::<Rect>(v.clone()).ok());
            handle.send(Event::SubmitProposal {
                proposal: Proposal {
                    task_id: brief.task_id.clone(),
                    revision: snap.revision,
                    epoch: snap.epoch,
                    step_id: format!("live-step-{}", now_ms()),
                    observation_id: format!("obs-{}", now_ms()),
                    label,
                    target,
                    action,
                    effect,
                    expected_result,
                },
                now_ms: now_ms(),
                target_context: "Active window".into(),
            });
            json!({ "ok": true, "queued_for_guard": true })
        }
        _ => json!({ "ok": false, "error": "unsupported tool" }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoken_controls_require_a_matching_review_or_pause() {
        assert_eq!(
            VoiceTarget::Plan(4).command("Gem, I approve.", 0),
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
            eprintln!("{model:?} received {} ms of greeting audio", pcm.len() / 48);
            assert!(pcm.len() > 4800);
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
}
