use std::sync::atomic::{AtomicBool, Ordering};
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
use tauri::{AppHandle, Emitter};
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
    inner: Arc<Mutex<Option<ActiveSession>>>,
    connecting: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
}

struct ActiveSession {
    session: LiveSession,
    started_at_ms: u64,
    cancel: CancellationToken,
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
            inner: Arc::new(Mutex::new(None)),
            connecting: Arc::new(AtomicBool::new(false)),
            last_error: Arc::new(Mutex::new(None)),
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
        let error = self.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let connecting = self.connecting.load(Ordering::Acquire);
        match guard.as_ref() {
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

    pub fn is_connected(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    pub fn flush_audio(&self) {
        self.playback.flush();
        self.playback.set_ducked(false);
    }

    pub fn frames(&self) -> Arc<Mutex<FrameCache>> {
        Arc::clone(&self.frames)
    }

    pub fn stop(&self) {
        self.connecting.store(false, Ordering::Release);
        self.flush_audio();
        let prev = self.inner.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(active) = prev {
            self.record_elapsed(&active.session, active.started_at_ms);
            active.cancel.cancel();
            active.session.close();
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

    pub async fn connect(
        &self,
        model: LiveModel,
        api_key: String,
        handle: TaskHandle,
        seed_context: Option<String>,
    ) -> Result<String, String> {
        let allow_greeting = seed_context.is_none();
        self.connect_inner(model, api_key, handle, seed_context, allow_greeting)
            .await
    }

    async fn connect_inner(
        &self,
        model: LiveModel,
        api_key: String,
        handle: TaskHandle,
        seed_context: Option<String>,
        allow_greeting: bool,
    ) -> Result<String, String> {
        self.stop();
        self.connecting.store(true, Ordering::Release);
        handle.send(Event::RefreshSnapshot);

        let prefs = self
            .voice_prefs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let should_greet = prefs.greet_on_connect && allow_greeting;
        let mut system_instruction = DEFAULT_SYSTEM_INSTRUCTION.to_string();
        if should_greet {
            system_instruction.push_str(
                " Immediately greet the user aloud in one short, friendly sentence as soon as the session starts, without waiting for them to speak first.",
            );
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
        let (session, inbound) = match LiveSession::connect(cfg).await {
            Ok(pair) => {
                let dur = now_ms().saturating_sub(t0);
                self.telemetry.record(
                    "live_connect",
                    format!("Connected ({})", model.as_str()),
                    Some(dur),
                    true,
                    None,
                );
                self.telemetry.mark_turn_start();
                self.emit_telemetry();
                pair
            }
            Err(e) => {
                let dur = now_ms().saturating_sub(t0);
                self.connecting.store(false, Ordering::Release);
                let msg = e.to_string();
                self.telemetry.record(
                    "live_connect",
                    format!("Connect failed ({})", model.as_str()),
                    Some(dur),
                    false,
                    Some(msg.clone()),
                );
                self.emit_telemetry();
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
                handle.send(Event::RefreshSnapshot);
                return Err(msg);
            }
        };
        self.connecting.store(false, Ordering::Release);
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let interaction_id = session.interaction_id().to_string();

        let started_at_ms = now_ms();
        let cancel = CancellationToken::new();
        self.playback.push_chime(true);
        let refresh_handle = handle.clone();
        let greet_session = session.clone();
        let audio_stop = self.spawn_audio_thread(&handle, session.clone(), cancel.clone());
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

        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = Some(ActiveSession {
            session,
            started_at_ms,
            cancel,
            audio_stop,
        });
        refresh_handle.send(Event::RefreshSnapshot);

        // Live 1 is turn-based and waits for a user turn before speaking.
        if model == LiveModel::Live1 && should_greet {
            let _ = greet_session
                .send(LiveOutbound::TextTurn(
                    "Give a brief, friendly one-sentence greeting and let me know you're listening."
                        .into(),
                ))
                .await;
        }
        Ok(interaction_id)
    }

    async fn reconnect_in_place(
        &self,
        model: LiveModel,
        api_key: String,
        interaction_id: String,
        handle: TaskHandle,
    ) -> Result<(), String> {
        let (session, inbound) = LiveSession::reconnect(model, &api_key, interaction_id.clone())
            .await
            .map_err(|e| e.to_string())?;
        self.stop();
        let started_at_ms = now_ms();
        let cancel = CancellationToken::new();
        let audio_stop = self.spawn_audio_thread(&handle, session.clone(), cancel.clone());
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
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = Some(ActiveSession {
            session,
            started_at_ms,
            cancel,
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
        let current = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(|a| a.session.clone())
        };

        match current {
            Some(sess) if sess.model() == LiveModel::Live1 => {
                self.telemetry.mark_turn_start();
                sess.send(LiveOutbound::TextTurn(text))
                    .await
                    .map_err(|e| e.to_string())
            }
            Some(_) => {
                let snap = handle.snapshot();
                if snap.phase == TaskPhase::Running {
                    handle.interrupt_now(InterruptReason::PauseButton);
                }
                let seed = format!(
                    "Handoff from Duplex 1 (mode={:?}, phase={:?}, rev={}, completed_steps={}). Continue assisting the user with their next typed message.",
                    snap.mode, snap.phase, snap.revision, snap.completed_steps
                );
                self.connect_inner(LiveModel::Live1, api_key, handle, Some(seed), false)
                    .await?;
                let next_sess = self
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map(|a| a.session.clone())
                    .ok_or_else(|| "Live 1 session closed immediately after handoff".to_string())?;
                self.telemetry.mark_turn_start();
                next_sess
                    .send(LiveOutbound::TextTurn(text))
                    .await
                    .map_err(|e| e.to_string())
            }
            None => {
                self.connect_inner(LiveModel::Live1, api_key, handle, None, false)
                    .await?;
                let next_sess = self
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map(|a| a.session.clone())
                    .ok_or_else(|| "Live 1 session closed immediately after connect".to_string())?;
                self.telemetry.mark_turn_start();
                next_sess
                    .send(LiveOutbound::TextTurn(text))
                    .await
                    .map_err(|e| e.to_string())
            }
        }
    }

    fn spawn_audio_thread(
        &self,
        handle: &TaskHandle,
        session: LiveSession,
        cancel: CancellationToken,
    ) -> Option<std::sync::mpsc::SyncSender<()>> {
        let (mic_tx, mut mic_rx) = mpsc::channel::<Vec<u8>>(64);
        let (stop_tx, stop_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let latch = handle.latch().clone();
        let onset_handle = handle.clone();
        let playback = self.playback.clone();
        let audio_rt = self.clone();

        let _ = std::thread::Builder::new()
            .name("gemdive-audio".into())
            .spawn(move || {
                let streams = start_streams(latch, mic_tx, playback, move |epoch| {
                    onset_handle.send(Event::Interrupt {
                        reason: InterruptReason::SpeechOnset,
                        latch_epoch: Some(epoch),
                    });
                });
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
                let _ = stop_rx.recv();
                drop(streams);
            });

        let is_duplex = session.model() == LiveModel::Duplex1;
        tokio::spawn(async move {
            let mut silence_tick = tokio::time::interval(Duration::from_millis(100));
            let silence = silence_chunk_100ms();
            let mut saw_mic = false;
            loop {
                tokio::select! {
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
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = usage_tick.tick() => {
                        runtime.record_elapsed(&session, started_at_ms);
                    }
                    ev = inbound.recv() => {
                        let Some(ev) = ev else { break };
                        match ev {
                            LiveInbound::SessionReady { .. } => {
                                handle.send(Event::RefreshSnapshot);
                            }
                            LiveInbound::AudioDelta { pcm24k_le } => {
                                if runtime.telemetry.record_first_audio_if_pending().is_some() {
                                    runtime.emit_telemetry();
                                }
                                playback.push_pcm24k_le(&pcm24k_le);
                            }
                            LiveInbound::Interrupted => {
                                runtime.flush_audio();
                            }
                            LiveInbound::UserTranscript { text, is_final } => {
                                handle.send(Event::SetTranscript(Some(format!("You: {text}"))));
                                if is_final {
                                    runtime.telemetry.mark_turn_start();
                                    if let Some(LocalCommand::Interrupt(reason)) =
                                        gemdive_core::parse_local_command(&text)
                                    {
                                        handle.interrupt_now(reason);
                                    }
                                }
                            }
                            LiveInbound::ModelTranscript { text, .. } => {
                                if runtime
                                    .telemetry
                                    .record_first_transcript_if_pending(&text)
                                    .is_some()
                                {
                                    runtime.emit_telemetry();
                                }
                                handle.send(Event::SetTranscript(Some(text)));
                            }
                            LiveInbound::ToolCall { call_id, name, arguments } => {
                                let t_tool = now_ms();
                                let out = handle_tool_call(&handle, &name, &arguments);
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
                                session.try_send(LiveOutbound::ToolResult {
                                    call_id,
                                    name,
                                    output: out,
                                    is_error,
                                });
                            }
                            LiveInbound::RequiresReconnection { interaction_id } => {
                                // Freeze work without restoring execution grants;
                                // detach so the user can explicitly resume on reconnect.
                                handle.interrupt_now(InterruptReason::PauseButton);
                                let id = interaction_id
                                    .unwrap_or_else(|| session.interaction_id().to_string());
                                warn!(%id, "live session requires reconnection; freezing work");
                                if let Err(err) = runtime
                                    .reconnect_in_place(model, api_key.clone(), id, handle.clone())
                                    .await
                                {
                                    warn!(%err, "reconnect failed; session closed");
                                    runtime.stop();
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
                                runtime.stop();
                                handle.send(Event::RefreshSnapshot);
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
                                *runtime.last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(message);
                                runtime.stop();
                                handle.send(Event::RefreshSnapshot);
                                break;
                            }
                            LiveInbound::ServerEvent {
                                event_type,
                                preview,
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
                                        event_type != "attach.timeout",
                                        Some(preview),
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
            "completed_steps": snap.completed_steps,
        }),
        "request_pause" => {
            handle.interrupt_now(InterruptReason::PauseButton);
            json!({ "ok": true, "paused": true })
        }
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
            let brief = TaskBrief {
                task_id: format!("task-{}", now_ms()),
                revision: snap.revision + 1,
                goal,
                allowed_apps: vec![],
                prohibited: vec![],
                success_check,
            };
            if name == "propose_task" {
                handle.send(Event::StartTask { brief });
            } else {
                handle.send(Event::ReviseTask { brief });
            }
            json!({ "ok": true, "awaiting_user_approval": true })
        }
        "request_step" => {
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
            let effect: EffectKind = args
                .get("effect")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or(EffectKind::Edit);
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
                    task_id: format!("task-rev-{}", snap.revision),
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
