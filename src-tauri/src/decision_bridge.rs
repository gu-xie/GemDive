//! Swappable **Gemini Decision 2** silent direct-audio engine and `jevdrive`-style
//! multi-step goal-execution loop (`POST /v1beta/decisions`, zero output tokens).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gemdive_audio::{start_gated_streams, EnergyVad, PlaybackQueue, INPUT_SAMPLE_RATE};
use gemdive_capture::{list_displays, resolve_display};
use gemdive_core::{
    ActionKind, EffectKind, Event, InterruptReason, MemoryStore, Mode, Proposal, TaskHandle,
    TaskPhase, UsageEntry,
};
use gemdive_gemini::decision::{
    decide_audio_action, decide_do_route, pcm16le_to_wav, verify_and_drive_task, CandidateControl,
    DoRoute, DriveDirective,
};
use gemdive_gemini::MODEL_DECISION_2;
use gemdive_input::{collect_visible_controls, is_secure_event_input_enabled, AxControl};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::telemetry::TelemetryLog;
use crate::{AppState, TELEMETRY_EVENT};

/// Keep ~200 ms of 16 kHz mono PCM (6,400 bytes) before VAD onset so the first
/// syllable of short commands like `"up"` is never clipped.
const PRE_ROLL_BYTES: usize = (INPUT_SAMPLE_RATE as usize) * 2 / 5;
/// Drop ultra-short transient clicks shorter than ~100 ms of speech.
const MIN_UTTERANCE_BYTES: usize = (INPUT_SAMPLE_RATE as usize) * 2 / 10;
/// Cap utterance buffer at 4.0 s (~128 KB PCM) to bound latency and payload size.
const MAX_UTTERANCE_BYTES: usize = (INPUT_SAMPLE_RATE as usize) * 2 * 4;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum DecisionAction {
    Interrupt(InterruptReason),
    Resume,
    SetMode(Mode),
    NextScreen,
    Step {
        label: String,
        action: ActionKind,
        effect: EffectKind,
    },
}

pub(crate) fn parse_decision_choice(choice: &str, controls: &[AxControl]) -> Option<DecisionAction> {
    let key = |k: &str, label: &str| {
        Some(DecisionAction::Step {
            label: label.into(),
            action: ActionKind::KeyChord {
                key: k.into(),
                modifiers: vec![],
            },
            effect: EffectKind::Navigate,
        })
    };
    let cmd_key = |k: &str, label: &str, effect: EffectKind| {
        Some(DecisionAction::Step {
            label: label.into(),
            action: ActionKind::KeyChord {
                key: k.into(),
                modifiers: vec!["cmd".into()],
            },
            effect,
        })
    };
    match choice {
        "none" | "" => None,
        "stop" => Some(DecisionAction::Interrupt(InterruptReason::StopPhrase)),
        "pause" => Some(DecisionAction::Interrupt(InterruptReason::PauseButton)),
        "resume" => Some(DecisionAction::Resume),
        "mode:talk" => Some(DecisionAction::SetMode(Mode::Talk)),
        "mode:watch" => Some(DecisionAction::SetMode(Mode::Watch)),
        "mode:do" => Some(DecisionAction::SetMode(Mode::Do)),
        "screen:next" => Some(DecisionAction::NextScreen),
        "key:up" => key("up", "Up arrow"),
        "key:down" => key("down", "Down arrow"),
        "key:left" => key("left", "Left arrow"),
        "key:right" => key("right", "Right arrow"),
        "key:space" => key("space", "Space"),
        "key:enter" => key("enter", "Enter"),
        "key:tab" => key("tab", "Tab"),
        "key:backspace" => key("backspace", "Backspace"),
        "scroll:down" => Some(DecisionAction::Step {
            label: "Scroll down".into(),
            action: ActionKind::Scroll {
                dx: 0,
                dy: -420,
                at: None,
            },
            effect: EffectKind::Navigate,
        }),
        "scroll:up" => Some(DecisionAction::Step {
            label: "Scroll up".into(),
            action: ActionKind::Scroll {
                dx: 0,
                dy: 420,
                at: None,
            },
            effect: EffectKind::Navigate,
        }),
        "scroll:left" => Some(DecisionAction::Step {
            label: "Scroll left".into(),
            action: ActionKind::Scroll {
                dx: 320,
                dy: 0,
                at: None,
            },
            effect: EffectKind::Navigate,
        }),
        "scroll:right" => Some(DecisionAction::Step {
            label: "Scroll right".into(),
            action: ActionKind::Scroll {
                dx: -320,
                dy: 0,
                at: None,
            },
            effect: EffectKind::Navigate,
        }),
        "key:cmd+t" => cmd_key("t", "New tab (⌘T)", EffectKind::Navigate),
        "key:cmd+w" => cmd_key("w", "Close tab (⌘W)", EffectKind::Navigate),
        "key:cmd+r" => cmd_key("r", "Reload (⌘R)", EffectKind::Navigate),
        "key:cmd+z" => cmd_key("z", "Undo (⌘Z)", EffectKind::Edit),
        "key:cmd+c" => cmd_key("c", "Copy (⌘C)", EffectKind::Read),
        "key:cmd+v" => cmd_key("v", "Paste (⌘V)", EffectKind::Edit),
        "key:cmd+[" => cmd_key("[", "Back (⌘[)", EffectKind::Navigate),
        "key:cmd+]" => cmd_key("]", "Forward (⌘])", EffectKind::Navigate),
        other => {
            let id_str = other.strip_prefix("click:")?;
            let idx = id_str.parse::<usize>().ok()?.checked_sub(1)?;
            let ctrl = controls.get(idx)?;
            let label = if ctrl.title.trim().is_empty() {
                format!("Click {}", ctrl.role)
            } else {
                format!("Click {}", ctrl.title.trim())
            };
            Some(DecisionAction::Step {
                label,
                action: ActionKind::Click {
                    at: ctrl.rect.center(),
                },
                effect: EffectKind::Navigate,
            })
        }
    }
}

fn to_candidates(controls: &[AxControl]) -> Vec<CandidateControl> {
    controls
        .iter()
        .enumerate()
        .map(|(i, c)| CandidateControl {
            id: (i + 1).to_string(),
            label: c.title.clone(),
            context: c.role.clone(),
        })
        .collect()
}

/// Starts a direct-audio **Gemini Decision 2** session using local VAD segmentation.
/// Returns a handle channel that stops the CoreAudio thread when sent or dropped.
pub(crate) fn spawn_decision_audio_session(
    app: AppHandle,
    api_key: String,
    handle: TaskHandle,
    playback: PlaybackQueue,
    memory: MemoryStore,
    telemetry: Arc<TelemetryLog>,
    cancel: CancellationToken,
) -> std::sync::mpsc::SyncSender<()> {
    let (mic_tx, mut mic_rx) = mpsc::channel::<Vec<u8>>(64);
    let (stop_tx, stop_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let stream_cancel = cancel.clone();
    let audio_tel = Arc::clone(&telemetry);
    let transmit = app.state::<AppState>().live.transmit.clone();
    let capture_gate = transmit.clone();
    let audio_app = app.clone();
    let audio_playback = playback.clone();

    let _ = std::thread::Builder::new()
        .name("gemdive-d2-audio".into())
        .spawn(move || {
            while !stream_cancel.is_cancelled() {
                let streams = start_gated_streams(
                    mic_tx.clone(),
                    audio_playback.clone(),
                    capture_gate.clone(),
                );
                let desc = streams.describe();
                info!(has_input = streams.has_input(), %desc, "Decision 2 audio initialized");
                audio_tel.record(
                    "audio",
                    format!("Decision 2 audio (in={})", streams.has_input()),
                    Some(0),
                    streams.has_input(),
                    Some(desc),
                );
                let _ = audio_app.emit(TELEMETRY_EVENT, &audio_tel.snapshot());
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

    tokio::spawn(async move {
        // 40 ms onset (2 × 20 ms), 200 ms hangover (10 × 20 ms) for crisp utterance ends.
        let mut vad = EnergyVad::new(0.022, 2, 10);
        let mut pre_roll: VecDeque<u8> = VecDeque::with_capacity(PRE_ROLL_BYTES + 1024);
        let mut utterance: Vec<u8> = Vec::new();
        let mut was_speaking = false;
        let mut f32_buf: Vec<f32> = Vec::with_capacity(512);

        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                maybe_chunk = mic_rx.recv() => {
                    let Some(mut chunk) = maybe_chunk else { break; };
                    if !transmit.load(Ordering::Acquire){chunk.fill(0);}
                    f32_buf.clear();
                    for pair in chunk.as_chunks::<2>().0 {
                        f32_buf.push(i16::from_le_bytes(*pair) as f32 / 32768.0);
                    }
                    let playback_rms = playback.recent_rms();
                    let _ = vad.process_with_echo_floor(&f32_buf, playback_rms);
                    let speaking = vad.is_speaking();

                    if speaking && !was_speaking {
                        utterance.clear();
                        utterance.extend(pre_roll.iter().copied());
                        utterance.extend_from_slice(&chunk);
                    } else if speaking || was_speaking {
                        utterance.extend_from_slice(&chunk);
                    } else {
                        for &b in &chunk {
                            if pre_roll.len() >= PRE_ROLL_BYTES {
                                pre_roll.pop_front();
                            }
                            pre_roll.push_back(b);
                        }
                    }

                    let ended = (was_speaking && !speaking)
                        || (speaking && utterance.len() >= MAX_UTTERANCE_BYTES);
                    was_speaking = speaking && utterance.len() < MAX_UTTERANCE_BYTES;

                    if ended {
                        let pcm = std::mem::take(&mut utterance);
                        pre_roll.clear();
                        if pcm.len() < MIN_UTTERANCE_BYTES {
                            continue;
                        }
                        if cancel.is_cancelled() {
                            break;
                        }
                        let wav = pcm16le_to_wav(&pcm, INPUT_SAMPLE_RATE);
                        let snap = handle.snapshot();
                        let audio_id=format!("audio-{}-{}",snap.epoch,now_ms());
                        if snap.mode==Mode::Do && snap.gate_open {
                            let display=app.state::<AppState>().live.active_display_option();
                            if let Some(observation)=crate::observations::settled(display,audio_id.clone()).await {
                                if !cancel.is_cancelled() && handle.latch().allows(snap.epoch) {
                                    app.state::<AppState>().working.lock().unwrap().insert(audio_id.clone(),observation);
                                }
                            }
                        }
                        let controls = if snap.mode == Mode::Do {
                            tokio::task::spawn_blocking(|| collect_visible_controls(40))
                                .await
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        let candidates = to_candidates(&controls);
                        let multi_display = list_displays().len() > 1;
                        let t0 = Instant::now();
                        match decide_audio_action(&api_key, &wav, &candidates, multi_display).await {
                            Ok(res) => {
                                let ms = t0.elapsed().as_millis() as u64;
                                telemetry.record(
                                    "decision2",
                                    format!("Audio → {}", res.choice),
                                    Some(ms),
                                    true,
                                    Some(format!(
                                        "conf={:.2} margin={:.2} cmd={:.2}",
                                        res.confidence, res.margin, res.is_command_prob
                                    )),
                                );
                                let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
                                let _ = memory.record_usage(&UsageEntry {
                                    request_id: format!("d2a-{}", now_ms()),
                                    model: MODEL_DECISION_2.into(),
                                    duplex_seconds: 0,
                                    input_tokens: res.usage.input_tokens,
                                    output_tokens: res.usage.output_tokens,
                                    recorded_at_ms: now_ms(),
                                });
                                if res.is_command_prob >= 0.55
                                    && res.confidence >= 0.50
                                    && res.margin >= 0.15
                                {
                                    if let Some(act) = parse_decision_choice(&res.choice, &controls) {
                                        if !cancel.is_cancelled() && handle.snapshot().epoch==snap.epoch {
                                            dispatch_decision_action(&app, &handle, act, ms,audio_id);
                                        }
                                    }
                                }
                            }
                            Err(err) => {
                                let ms = t0.elapsed().as_millis() as u64;
                                warn!(%err, "Decision 2 audio classification failed");
                                telemetry.record(
                                    "decision2",
                                    "Audio classification",
                                    Some(ms),
                                    false,
                                    Some(err.to_string()),
                                );
                                let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
                            }
                        }
                    }
                }
            }
        }
    });

    stop_tx
}

fn dispatch_decision_action(
    app: &AppHandle,
    handle: &TaskHandle,
    act: DecisionAction,
    ms: u64,
    observation_id: String,
) {
    match act {
        DecisionAction::Interrupt(reason) => {
            handle.interrupt_now(reason);
        }
        DecisionAction::Resume => handle.send(Event::Resume),
        DecisionAction::SetMode(mode) => {
            handle.send(Event::SetMode(mode));
            handle.send(Event::SetTranscript(Some(format!("You: {mode:?} mode ({ms} ms)"))));
        }
        DecisionAction::NextScreen => {
            let displays = list_displays();
            if displays.len() > 1 {
                let active_id = app
                    .try_state::<AppState>()
                    .and_then(|s| s.live.active_display_option());
                let cur = resolve_display(active_id)
                    .and_then(|d| displays.iter().position(|x| x.id == d.id))
                    .unwrap_or(0);
                if let Some(next) = displays.get((cur + 1) % displays.len()) {
                    crate::select_display(app, next.id);
                    handle.send(Event::SetTranscript(Some(format!(
                        "You: Display {} ({ms} ms)",
                        next.index
                    ))));
                }
            }
        }
        DecisionAction::Step {
            label,
            action,
            effect,
        } => {
            let snap = handle.snapshot();
            let Some(brief) = snap.active_brief.as_ref().filter(|_| {
                !snap.standby
                    && snap.mode == Mode::Do
                    && snap.phase == TaskPhase::Running
                    && snap.gate_open
                    && snap.pending_consent.is_none()
                    && snap.permissions.accessibility
            }) else {
                handle.send(Event::SetTranscript(Some(format!(
                    "You: {label} (switch to Do & approve plan)"
                ))));
                return;
            };
            static D2_SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = D2_SEQ.fetch_add(1, Ordering::Relaxed);
            let ts = now_ms();
            handle.send(Event::SubmitProposal {
                proposal: Proposal {
                    task_id: brief.task_id.clone(),
                    revision: snap.revision,
                    epoch: snap.epoch,
                    step_id: format!("d2-{ts}-{seq}"),
                    observation_id,
                    label: label.clone(),
                    target: None,
                    action,
                    effect,
                    expected_result: label.clone(),
                },
                now_ms: ts,
                target_context: "Gemini Decision 2".into(),
            });
            handle.send(Event::SetTranscript(Some(format!("You: {label} ({ms} ms)"))));
        }
    }
}

fn can_capture_and_upload(
    app: &AppHandle,
    handle: &TaskHandle,
    run: &gemdive_core::controller::PlanningRun,
    display: Option<u32>,
    cancel: &CancellationToken,
) -> bool {
    if cancel.is_cancelled() || is_secure_event_input_enabled() {
        return false;
    }
    let snap = handle.snapshot();
    run.matches(&snap)
        && handle.latch().allows(snap.epoch)
        && !snap.standby
        && snap.mode == Mode::Do
        && snap.phase == TaskPhase::Running
        && snap.gate_open
        && snap.pending_consent.is_none()
        && snap.permissions.accessibility
        && snap.permissions.screen_recording
        && app.state::<AppState>().live.active_display_option() == display
}

/// Runs a closed-loop multimodal verify-and-drive goal loop powered by
/// `gemini-decision-2` (live JPEG screenshot + Accessibility controls + action
/// history, zero output tokens). After every step Decision 2 visually verifies
/// whether the requested task is complete and either finishes, executes the
/// next direct control/scroll/Enter action, or escalates to the Hydrogen visual
/// planner for typing/web navigation before re-verifying multimodally.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_decision_goal_loop(
    app: &AppHandle,
    api_key: &str,
    handle: &TaskHandle,
    memory: &MemoryStore,
    telemetry: &TelemetryLog,
    goal: &str,
    max_steps: usize,
    cancel: &CancellationToken,
) -> Value {
    const MAX_PLAN_ESCALATIONS: usize = 3;
    let run = handle.begin_planning();
    let limit = max_steps.clamp(1, 12);
    let mut history: Vec<String> = Vec::new();
    let mut plan_escalations = 0usize;
    let mut consecutive_failures = 0usize;
    let mut last_done_prob = 0.0f64;

    for _step in 0..limit {
        if cancel.is_cancelled() {
            return json!({ "ok": false, "status": "cancelled", "steps_taken": history.len(), "history": history });
        }
        if is_secure_event_input_enabled() {
            return json!({ "ok": false, "status": "handoff", "reason": "secure_input", "steps_taken": history.len(), "history": history });
        }
        let snap = handle.snapshot();
        let Some(brief) = snap.active_brief.as_ref().filter(|_| {
            run.matches(&snap)
                && !snap.standby
                && snap.mode == Mode::Do
                && snap.phase == TaskPhase::Running
                && snap.gate_open
                && snap.pending_consent.is_none()
                && snap.permissions.accessibility
        }) else {
            return json!({
                "ok": false,
                "status": "handoff",
                "reason": "no_running_do_task",
                "steps_taken": history.len(),
                "history": history,
            });
        };

        let display = app.state::<AppState>().live.active_display_option();
        if !can_capture_and_upload(app, handle, &run, display, cancel) {
            return json!({"ok":false,"status":"cancelled","steps_taken":history.len(),"history":history});
        }
        let observation_id = format!("goal-{}-{}", snap.epoch, now_ms());
        let Some(observation) = crate::observations::settled(display, observation_id.clone()).await
        else {
            return json!({"ok":false,"status":"handoff","reason":"unstable_screen","steps_taken":history.len(),"history":history});
        };
        if !can_capture_and_upload(app, handle, &run, display, cancel) {
            return json!({"ok":false,"status":"cancelled","steps_taken":history.len(),"history":history});
        }
        let frame_for_jpeg = Arc::clone(&observation.frame);
        let jpeg_res = tokio::task::spawn_blocking(move || frame_for_jpeg.encode_live_jpeg()).await;
        let Ok(Ok(jpeg)) = jpeg_res else {
            return json!({"ok":false,"status":"handoff","reason":"jpeg_encode_failed","steps_taken":history.len(),"history":history});
        };
        app.state::<AppState>()
            .working
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(observation_id.clone(), observation);

        let controls = tokio::task::spawn_blocking(|| collect_visible_controls(60))
            .await
            .unwrap_or_default();
        if !can_capture_and_upload(app, handle, &run, display, cancel) {
            return json!({"ok":false,"status":"cancelled","steps_taken":history.len(),"history":history});
        }
        let candidates = to_candidates(&controls);
        let t0 = Instant::now();
        let res = match verify_and_drive_task(
            api_key,
            goal,
            Some(&brief.success_check),
            &history,
            &candidates,
            &jpeg,
        )
        .await
        {
            Ok(r) => r,
            Err(err) => {
                let ms = t0.elapsed().as_millis() as u64;
                telemetry.record(
                    "decision2",
                    "Verify & Drive",
                    Some(ms),
                    false,
                    Some(err.to_string()),
                );
                let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
                return json!({
                    "ok": false,
                    "status": "handoff",
                    "reason": err.to_string(),
                    "steps_taken": history.len(),
                    "history": history,
                });
            }
        };
        last_done_prob = res.done_prob;
        let ms = t0.elapsed().as_millis() as u64;
        telemetry.record(
            "decision2",
            format!("Verify & Drive → {}", res.next_choice),
            Some(ms),
            true,
            Some(format!(
                "done={:.2} conf={:.2} margin={:.2} blk={:.2}",
                res.done_prob, res.confidence, res.margin, res.blocked_prob
            )),
        );
        let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
        let _ = memory.record_usage(&UsageEntry {
            request_id: format!("d2v-{}", now_ms()),
            model: MODEL_DECISION_2.into(),
            duplex_seconds: 0,
            input_tokens: res.usage.input_tokens,
            output_tokens: res.usage.output_tokens,
            recorded_at_ms: now_ms(),
        });

        if cancel.is_cancelled()
            || !run.matches(&handle.snapshot())
            || !handle.latch().allows(snap.epoch)
        {
            return json!({"ok":false,"status":"cancelled","steps_taken":history.len(),"history":history});
        }

        let mut directive = res.directive();
        if consecutive_failures >= 2 && !matches!(directive, DriveDirective::VerifiedComplete | DriveDirective::Blocked) {
            directive = DriveDirective::EscalateToPlanner;
        }

        match directive {
            DriveDirective::VerifiedComplete => {
                // Independent read-only multimodal confirmation pass on a fresh frame.
                if !can_capture_and_upload(app, handle, &run, display, cancel) {
                    return json!({"ok":false,"status":"cancelled","steps_taken":history.len(),"history":history});
                }
                let check_obs = crate::observations::settled(display, "confirm".into()).await;
                let confirm_jpeg = match check_obs {
                    Some(o) => tokio::task::spawn_blocking(move || o.frame.encode_live_jpeg())
                        .await
                        .ok()
                        .and_then(Result::ok),
                    None => None,
                };
                let Some(confirm_jpeg) =
                    confirm_jpeg.filter(|_| can_capture_and_upload(app, handle, &run, display, cancel))
                else {
                    return json!({"ok":false,"status":"unverified","reason":"no_stable_evidence","steps_taken":history.len(),"history":history});
                };
                let t_conf = Instant::now();
                let confirm = verify_and_drive_task(
                    api_key,
                    goal,
                    Some(&brief.success_check),
                    &[],
                    &[],
                    &confirm_jpeg,
                )
                .await;
                if cancel.is_cancelled() || !run.matches(&handle.snapshot()) || !handle.latch().allows(snap.epoch) {
                    return json!({"ok":false,"status":"cancelled","steps_taken":history.len(),"history":history});
                }
                match confirm {
                    Ok(v) => {
                        let _ = memory.record_usage(&UsageEntry {
                            request_id: format!("d2c-{}", now_ms()),
                            model: MODEL_DECISION_2.into(),
                            duplex_seconds: 0,
                            input_tokens: v.usage.input_tokens,
                            output_tokens: v.usage.output_tokens,
                            recorded_at_ms: now_ms(),
                        });
                        last_done_prob = v.done_prob;
                        if v.done_prob >= 0.80 && v.blocked_prob < 0.50 {
                            telemetry.record(
                                "decision2",
                                "Verified complete",
                                Some(t_conf.elapsed().as_millis() as u64),
                                true,
                                Some(format!("done={:.2}", v.done_prob)),
                            );
                            let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
                            return json!({
                                "ok": true,
                                "status": "done",
                                "verified": true,
                                "done_prob": v.done_prob,
                                "silent": true,
                                "steps_taken": history.len(),
                                "history": history,
                            });
                        }
                        // Confirmation showed task is NOT done yet — continue driving!
                        telemetry.record(
                            "decision2",
                            "Verify → continuing",
                            Some(t_conf.elapsed().as_millis() as u64),
                            true,
                            Some(format!("done={:.2}", v.done_prob)),
                        );
                        let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
                    }
                    Err(err) => {
                        telemetry.record(
                            "decision2",
                            "Verify confirm failed",
                            Some(t_conf.elapsed().as_millis() as u64),
                            false,
                            Some(err.to_string()),
                        );
                        let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
                    }
                }
                continue;
            }
            DriveDirective::Blocked => {
                return json!({
                    "ok": false,
                    "status": "blocked",
                    "reason": "blocked_by_dialog",
                    "done_prob": res.done_prob,
                    "blocked_prob": res.blocked_prob,
                    "steps_taken": history.len(),
                    "history": history,
                });
            }
            DriveDirective::EscalateToPlanner => {
                if plan_escalations >= MAX_PLAN_ESCALATIONS {
                    return json!({
                        "ok": false,
                        "status": "handoff",
                        "reason": "max_planner_escalations",
                        "done_prob": res.done_prob,
                        "steps_taken": history.len(),
                        "history": history,
                    });
                }
                plan_escalations += 1;
                let plan_ctx = if history.is_empty() {
                    format!(
                        "Multimodal verification indicates the task is not done yet (done_prob={:.2}). Inspect the current screen and execute the next action(s) needed to complete the goal.",
                        res.done_prob
                    )
                } else {
                    format!(
                        "Actions already attempted: {}. Multimodal verification indicates the task is still not done (done_prob={:.2}). Inspect the current screen and execute the next action(s) to drive it to completion without repeating already-succeeded steps.",
                        history.join(" -> "),
                        res.done_prob
                    )
                };
                let planned = tokio::select! {
                    biased;
                    _ = run.cancelled() => return json!({"ok":false,"status":"cancelled","steps_taken":history.len(),"history":history}),
                    _ = cancel.cancelled() => return json!({"ok":false,"status":"cancelled","steps_taken":history.len(),"history":history}),
                    r = crate::run_hydrogen_plan(app, goal.to_string(), Some(plan_ctx)) => r,
                };
                match planned {
                    Ok(report) if report.acknowledged > 0 => {
                        consecutive_failures = 0;
                        history.push(format!("Visual plan ({} steps)", report.acknowledged));
                        continue;
                    }
                    Ok(_) => {
                        consecutive_failures += 1;
                        history.push("Visual plan returned no actionable step".into());
                        if consecutive_failures >= 2 {
                            return json!({
                                "ok": false,
                                "status": "handoff",
                                "reason": "planner_no_progress",
                                "done_prob": res.done_prob,
                                "steps_taken": history.len(),
                                "history": history,
                            });
                        }
                        continue;
                    }
                    Err(err) => {
                        consecutive_failures += 1;
                        history.push(format!("Visual plan error: {err}"));
                        if consecutive_failures >= 2 {
                            return json!({
                                "ok": false,
                                "status": "handoff",
                                "reason": err,
                                "done_prob": res.done_prob,
                                "steps_taken": history.len(),
                                "history": history,
                            });
                        }
                        continue;
                    }
                }
            }
            DriveDirective::ClickControl(_)
            | DriveDirective::ScrollDown
            | DriveDirective::ScrollUp
            | DriveDirective::PressEnter => {
                let maybe_step = match directive {
                    DriveDirective::ScrollDown => Some((
                        "Scroll down".to_string(),
                        ActionKind::Scroll {
                            dx: 0,
                            dy: -420,
                            at: None,
                        },
                    )),
                    DriveDirective::ScrollUp => Some((
                        "Scroll up".to_string(),
                        ActionKind::Scroll {
                            dx: 0,
                            dy: 420,
                            at: None,
                        },
                    )),
                    DriveDirective::PressEnter => Some((
                        "Press Enter".to_string(),
                        ActionKind::KeyChord {
                            key: "enter".into(),
                            modifiers: vec![],
                        },
                    )),
                    DriveDirective::ClickControl(id_str) => id_str
                        .parse::<usize>()
                        .ok()
                        .and_then(|n| n.checked_sub(1))
                        .and_then(|i| controls.get(i))
                        .map(|ctrl| {
                            let lbl = if ctrl.title.trim().is_empty() {
                                format!("Click {}", ctrl.role)
                            } else {
                                format!("Click {}", ctrl.title.trim())
                            };
                            (lbl, ActionKind::Click { at: ctrl.rect.center() })
                        }),
                    _ => None,
                };
                let Some((label, action)) = maybe_step else {
                    consecutive_failures += 1;
                    continue;
                };

                // Avoid looping on the same direct control step 3 times in a row:
                // force visual planner escalation on the next cycle instead.
                if history.len() >= 2
                    && history[history.len() - 1] == label
                    && history[history.len() - 2] == label
                {
                    consecutive_failures = 2;
                    continue;
                }

                let epoch = snap.epoch;
                let snapshots = handle.subscribe();
                static LOOP_SEQ: AtomicU64 = AtomicU64::new(0);
                let seq = LOOP_SEQ.fetch_add(1, Ordering::Relaxed);
                let ts = now_ms();
                let step_id = format!("d2l-{ts}-{seq}");
                handle.send(Event::SubmitProposal {
                    proposal: Proposal {
                        task_id: brief.task_id.clone(),
                        revision: snap.revision,
                        epoch,
                        step_id: step_id.clone(),
                        observation_id,
                        label: label.clone(),
                        target: None,
                        action,
                        effect: EffectKind::Navigate,
                        expected_result: label.clone(),
                    },
                    now_ms: ts,
                    target_context: "Decision 2 verify-and-drive".into(),
                });
                let step_out = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return json!({"ok":false,"status":"cancelled","steps_taken":history.len(),"history":history}),
                    _ = run.cancelled() => return json!({"ok":false,"status":"cancelled","steps_taken":history.len(),"history":history}),
                    out = crate::live_bridge::step_result(
                        snapshots,
                        epoch,
                        step_id,
                        Duration::from_secs(65),
                    ) => out,
                };
                if step_out.get("ok") == Some(&Value::Bool(true)) {
                    consecutive_failures = 0;
                    history.push(label);
                } else {
                    let timed_out_or_stuck = step_out.get("timed_out") == Some(&Value::Bool(true))
                        || handle.snapshot().executing;
                    if timed_out_or_stuck && handle.latch().allows(epoch) {
                        handle.interrupt_now(InterruptReason::VerificationFailed);
                    }
                    let recoverable = step_out.get("recoverable") == Some(&Value::Bool(true));
                    if timed_out_or_stuck
                        || !recoverable
                        || !handle.latch().allows(epoch)
                        || step_out.get("gate_open") == Some(&Value::Bool(false))
                    {
                        return json!({
                            "ok": false,
                            "status": "interrupted",
                            "reason": if timed_out_or_stuck {
                                "step_timed_out"
                            } else {
                                "task_paused_or_stopped"
                            },
                            "step_error": step_out.get("error"),
                            "steps_taken": history.len(),
                            "history": history,
                        });
                    }
                    // Recoverable step failure (task stayed Running): log and adapt.
                    consecutive_failures += 1;
                    history.push(format!("Step retry needed ({label})"));
                }
            }
        }
    }

    // Final multimodal verification pass after the last step in case it
    // completed the goal on the final iteration.
    let display = app.state::<AppState>().live.active_display_option();
    if can_capture_and_upload(app, handle, &run, display, cancel) {
        if let Some(obs) = crate::observations::settled(display, "final-check".into()).await {
            if let Ok(Ok(jpeg)) =
                tokio::task::spawn_blocking(move || obs.frame.encode_live_jpeg()).await
            {
                if can_capture_and_upload(app, handle, &run, display, cancel) {
                    let snap = handle.snapshot();
                    let success_check = snap.active_brief.as_ref().map(|b| b.success_check.as_str());
                    let t_final = Instant::now();
                    if let Ok(v) = verify_and_drive_task(
                        api_key,
                        goal,
                        success_check,
                        &history,
                        &[],
                        &jpeg,
                    )
                    .await
                    {
                        let _ = memory.record_usage(&UsageEntry {
                            request_id: format!("d2f-{}", now_ms()),
                            model: MODEL_DECISION_2.into(),
                            duplex_seconds: 0,
                            input_tokens: v.usage.input_tokens,
                            output_tokens: v.usage.output_tokens,
                            recorded_at_ms: now_ms(),
                        });
                        if !cancel.is_cancelled()
                            && run.matches(&handle.snapshot())
                            && handle.latch().allows(snap.epoch)
                        {
                            last_done_prob = v.done_prob;
                            if v.done_prob >= 0.80 && v.blocked_prob < 0.50 {
                                telemetry.record(
                                    "decision2",
                                    "Final verify complete",
                                    Some(t_final.elapsed().as_millis() as u64),
                                    true,
                                    Some(format!("done={:.2}", v.done_prob)),
                                );
                                let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
                                return json!({
                                    "ok": true,
                                    "status": "done",
                                    "verified": true,
                                    "done_prob": v.done_prob,
                                    "silent": true,
                                    "steps_taken": history.len(),
                                    "history": history,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    json!({
        "ok": false,
        "status": "max_steps",
        "verified": false,
        "done_prob": last_done_prob,
        "silent": true,
        "steps_taken": history.len(),
        "history": history,
    })
}

/// Outcome of routing a Do-mode text instruction through `gemini-decision-2`.
#[derive(Debug)]
pub(crate) enum DoRouteOutcome {
    Planned(crate::PlanReport),
    Blocked(String),
    /// Handled via the fast silent Decision 2 AX goal loop.
    GoalLoop(Value),
    /// Left for the active Live session to execute directly (or ignored as non-actionable).
    PassThrough,
    /// Ignored on a standalone Decision 2 session (not an actionable instruction).
    Ignored,
}

fn plan_outcome(result: Result<crate::PlanReport, String>) -> DoRouteOutcome {
    match result {
        Ok(report) if report.submitted > 0 => DoRouteOutcome::Planned(report),
        Ok(_) => DoRouteOutcome::Blocked("Planner returned no action".into()),
        Err(reason) => DoRouteOutcome::Blocked(reason),
    }
}

/// Uses `gemini-decision-2` (~150 ms, zero output tokens) to decide whether a
/// Do-mode instruction should execute directly, run a fast AX goal loop, or be
/// planned first with Gemini 4 Hydrogen.
///
/// When `force_execute` is `true` (standalone Decision 2 engine typed prompt),
/// `Execute` also runs through the 1-step goal loop; when `false` (Live 1 /
/// Duplex 1 session), `Execute` and low-confidence results pass back to Live.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn route_and_execute_do_prompt(
    app: &AppHandle,
    api_key: &str,
    handle: &TaskHandle,
    memory: &MemoryStore,
    telemetry: &Arc<TelemetryLog>,
    instruction: &str,
    force_execute: bool,
    on_claim: impl FnOnce(),
    cancel: &CancellationToken,
) -> DoRouteOutcome {
    let run = handle.begin_planning();
    if cancel.is_cancelled() || is_secure_event_input_enabled() {
        return DoRouteOutcome::Ignored;
    }
    let controls = tokio::task::spawn_blocking(|| collect_visible_controls(40))
        .await
        .unwrap_or_default();
    let candidates = to_candidates(&controls);
    let t0 = Instant::now();
    let result = tokio::select! {
        biased;
        _=run.cancelled()=>return DoRouteOutcome::Ignored,
        _=cancel.cancelled()=>return DoRouteOutcome::Ignored,
        r=decide_do_route(api_key,instruction,&candidates)=>r,
    };
    if !run.matches(&handle.snapshot()) {
        return DoRouteOutcome::Ignored;
    }
    let res = match result {
        Ok(r) => r,
        Err(err) => {
            let ms = t0.elapsed().as_millis() as u64;
            warn!(%err, "Decision 2 Do-mode routing failed");
            telemetry.record("decision2", "Route", Some(ms), false, Some(err.to_string()));
            let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
            return if force_execute {
                on_claim();
                DoRouteOutcome::GoalLoop(
                    run_decision_goal_loop(app, api_key, handle, memory, telemetry, instruction, 8, cancel).await,
                )
            } else {
                DoRouteOutcome::PassThrough
            };
        }
    };
    let ms = t0.elapsed().as_millis() as u64;
    telemetry.record(
        "decision2",
        format!("Route → {}", res.route.as_str()),
        Some(ms),
        true,
        Some(format!(
            "conf={:.2} margin={:.2} plan={:.2}",
            res.confidence, res.margin, res.needs_planning_prob
        )),
    );
    let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
    let _ = memory.record_usage(&UsageEntry {
        request_id: format!("d2r-{}", now_ms()),
        model: MODEL_DECISION_2.into(),
        duplex_seconds: 0,
        input_tokens: res.usage.input_tokens,
        output_tokens: res.usage.output_tokens,
        recorded_at_ms: now_ms(),
    });

    if cancel.is_cancelled() {
        return DoRouteOutcome::PassThrough;
    }

    let snap = handle.snapshot();
    if !run.matches(&snap) {
        return DoRouteOutcome::Ignored;
    }
    let can_dispatch = !snap.standby
        && snap.mode == Mode::Do
        && snap.phase == TaskPhase::Running
        && snap.gate_open
        && snap.pending_consent.is_none()
        && snap.permissions.accessibility;
    if !can_dispatch {
        return DoRouteOutcome::PassThrough;
    }

    match res.route {
        DoRoute::Plan
            if (res.confidence >= 0.55 && res.margin >= 0.25)
                || res.needs_planning_prob >= 0.55 =>
        {
            on_claim();
            let planned = tokio::select! {
                biased;
                _ = run.cancelled() => return DoRouteOutcome::Ignored,
                _ = cancel.cancelled() => return DoRouteOutcome::Ignored,
                r = crate::run_hydrogen_plan(app, instruction.to_string(), None) => r,
            };
            let outcome = plan_outcome(planned);
            // After Hydrogen's initial visual batch completes, let multimodal
            // Decision 2 verify whether the task is done and drive any
            // subsequent actions needed to reach verified completion.
            if matches!(outcome, DoRouteOutcome::Planned(_))
                && handle.latch().allows(snap.epoch)
                && !cancel.is_cancelled()
            {
                let follow_up = run_decision_goal_loop(
                    app,
                    api_key,
                    handle,
                    memory,
                    telemetry,
                    instruction,
                    6,
                    cancel,
                )
                .await;
                return DoRouteOutcome::GoalLoop(follow_up);
            }
            outcome
        }
        DoRoute::GoalLoop if res.confidence >= 0.60 => {
            on_claim();
            DoRouteOutcome::GoalLoop(
                run_decision_goal_loop(app, api_key, handle, memory, telemetry, instruction, 8, cancel).await,
            )
        }
        DoRoute::Execute if force_execute => {
            on_claim();
            DoRouteOutcome::GoalLoop(
                run_decision_goal_loop(app, api_key, handle, memory, telemetry, instruction, 1, cancel).await,
            )
        }
        DoRoute::Ignore if force_execute => DoRouteOutcome::Ignored,
        _ => DoRouteOutcome::PassThrough,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gemdive_core::{Point, Rect};

    #[test]
    fn planner_failure_and_abstention_never_fall_back() {
        for r in [Err("offline".to_string()), Ok(crate::PlanReport::default())] {
            assert!(matches!(plan_outcome(r), DoRouteOutcome::Blocked(_)));
        }
    }

    #[test]
    fn parses_decision_choices_including_ax_clicks() {
        let controls = vec![AxControl {
            role: "AXButton".into(),
            title: "Bluetooth".into(),
            rect: Rect {
                x: 100.0,
                y: 200.0,
                width: 80.0,
                height: 30.0,
            },
        }];
        assert_eq!(parse_decision_choice("none", &controls), None);
        assert_eq!(
            parse_decision_choice("mode:do", &controls),
            Some(DecisionAction::SetMode(Mode::Do))
        );
        assert_eq!(
            parse_decision_choice("screen:next", &controls),
            Some(DecisionAction::NextScreen)
        );
        assert_eq!(
            parse_decision_choice("click:1", &controls),
            Some(DecisionAction::Step {
                label: "Click Bluetooth".into(),
                action: ActionKind::Click {
                    at: Point { x: 140.0, y: 215.0 }
                },
                effect: EffectKind::Navigate,
            })
        );
        assert_eq!(parse_decision_choice("click:2", &controls), None);
    }
}
