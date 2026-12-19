//! Closed-loop, cross-platform simulation harness for GemDive.
//!
//! Runs the production `gemdive-core::TaskController`, lock-free `StopLatch`,
//! `gemdive-core::guard::validate_batch`, and `gemdive-gemini::live::LiveSession`
//! WebSocket client against an in-process scripted mock Gemini Live server and
//! a virtual desktop — with zero macOS OS hijack and zero external API calls.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use gemdive_core::{
    compile_batch_steps, compile_skill_batch, parse_step_templates, validate_batch, ActionKind,
    ApprovalChannel, BatchCompileContext, CommandHandler, ConsentRequest, EffectKind,
    ElementMarker, Event, InterruptReason, MemoryStore, Mode, PermissionsState, Point, Proposal,
    Rect, SavedSkill, StopLatch, TaskBrief, TaskController, TaskHandle, TaskPhase, TaskSnapshot,
};
use gemdive_gemini::live::{
    encode_mcp_tool_name, gemdive_tool_declarations_with_external, parse_mcp_tool_name,
    ExternalTool, LiveInbound, LiveModel, LiveOutbound, LiveSession,
};
use gemdive_mcp::{McpHub, McpServerConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::{protocol::Role, Message};
use tokio_tungstenite::WebSocketStream;
use tokio_util::sync::CancellationToken;

pub const VIRTUAL_DISPLAY_WIDTH: f64 = 1280.0;
pub const VIRTUAL_DISPLAY_HEIGHT: f64 = 800.0;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorUpdate {
    pub x: f64,
    pub y: f64,
    pub gliding: bool,
    pub following: bool,
    pub origin_x: f64,
    pub origin_y: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SimEvent {
    Snapshot {
        snapshot: Box<TaskSnapshot>,
    },
    Cursor {
        cursor: CursorUpdate,
    },
    Dispatch {
        step_id: String,
        epoch: u64,
        label: String,
        action: ActionKind,
        effect: EffectKind,
    },
    Protocol {
        direction: String,
        summary: String,
    },
    Scenario {
        name: String,
        status: String,
        detail: String,
    },
}

/// Fault-injection controls for the virtual desktop environment.
#[derive(Debug, Default)]
pub struct VirtualDesktopState {
    pub target_shifted: AtomicBool,
    pub window_occluded: AtomicBool,
    pub secure_input: AtomicBool,
    pub verification_succeeds: AtomicBool,
    pub auto_verify_dispatches: AtomicBool,
    pub working_notes: Mutex<String>,
    pub cursor: Mutex<Point>,
    pub dispatched_log: Mutex<Vec<Proposal>>,
    pub protocol_log: Mutex<Vec<(String, String)>>,
    pub pending_browser_acks: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    pub step_outputs: Mutex<HashMap<String, Value>>,
    pub ui_elements: Mutex<Vec<ElementMarker>>,
    pub clipboard_text: Mutex<String>,
    pub opened_urls: Mutex<Vec<String>>,
    pub opened_apps: Mutex<Vec<String>>,
    pub screen_ocr_lines: Mutex<Vec<String>>,
}

impl VirtualDesktopState {
    pub fn new(auto_verify_dispatches: bool) -> Self {
        Self {
            target_shifted: AtomicBool::new(false),
            window_occluded: AtomicBool::new(false),
            secure_input: AtomicBool::new(false),
            verification_succeeds: AtomicBool::new(true),
            auto_verify_dispatches: AtomicBool::new(auto_verify_dispatches),
            working_notes: Mutex::new(String::new()),
            cursor: Mutex::new(Point { x: 640.0, y: 120.0 }),
            dispatched_log: Mutex::new(Vec::new()),
            protocol_log: Mutex::new(Vec::new()),
            pending_browser_acks: Mutex::new(HashMap::new()),
            step_outputs: Mutex::new(HashMap::new()),
            ui_elements: Mutex::new(Vec::new()),
            clipboard_text: Mutex::new(String::new()),
            opened_urls: Mutex::new(Vec::new()),
            opened_apps: Mutex::new(Vec::new()),
            screen_ocr_lines: Mutex::new(vec![
                "GemDive Speed Grid".into(),
                "Invoice #1042 · Status: Overdue · $49.00".into(),
            ]),
        }
    }
}

/// In-memory WebSocket server speaking the Gemini Interactions Live wire format
/// so `gemdive-gemini::live::LiveSession` runs its real protocol state machine.
pub struct MockLivePeer {
    server_tx: mpsc::UnboundedSender<Value>,
    client_frames: Arc<Mutex<Vec<Value>>>,
    frame_notify: broadcast::Sender<Value>,
}

impl MockLivePeer {
    /// Connects a real `LiveSession` to an in-memory WebSocket server.
    pub async fn connect() -> Result<(Self, LiveSession, mpsc::UnboundedReceiver<LiveInbound>), String>
    {
        let (a, b) = tokio::io::duplex(65_536);
        let client_ws = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
        let server_ws = WebSocketStream::from_raw_socket(b, Role::Server, None).await;

        let (server_tx, mut server_rx) = mpsc::unbounded_channel::<Value>();
        let client_frames: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let client_frames_bg = Arc::clone(&client_frames);
        let (frame_notify, _) = broadcast::channel::<Value>(128);
        let frame_notify_bg = frame_notify.clone();

        tokio::spawn(async move {
            let (mut ws_sink, mut ws_stream) = server_ws.split();
            // First frame from `LiveSession::attach_socket` must be `interaction.connect`.
            if let Some(Ok(Message::Text(txt))) = ws_stream.next().await {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    client_frames_bg.lock().unwrap().push(v.clone());
                    let _ = frame_notify_bg.send(v);
                }
                let _ = ws_sink
                    .send(Message::Text(
                        json!({"event_type": "interaction.connected"}).to_string().into(),
                    ))
                    .await;
            } else {
                return;
            }

            loop {
                tokio::select! {
                    maybe_out = server_rx.recv() => {
                        let Some(frame) = maybe_out else { break };
                        if ws_sink.send(Message::Text(frame.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    maybe_in = ws_stream.next() => {
                        match maybe_in {
                            Some(Ok(Message::Text(txt))) => {
                                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                                    client_frames_bg.lock().unwrap().push(v.clone());
                                    let _ = frame_notify_bg.send(v);
                                }
                            }
                            Some(Ok(Message::Binary(bin))) => {
                                if let Ok(v) = serde_json::from_slice::<Value>(&bin) {
                                    client_frames_bg.lock().unwrap().push(v.clone());
                                    let _ = frame_notify_bg.send(v);
                                }
                            }
                            Some(Ok(Message::Close(_))) | None => break,
                            _ => {}
                        }
                    }
                }
            }
        });

        let (session, inbound) = LiveSession::attach_socket(
            LiveModel::Live1,
            "sim-interaction-1".into(),
            client_ws,
            Duration::from_secs(2),
        )
        .await
        .map_err(|e| e.to_string())?;

        Ok((
            Self {
                server_tx,
                client_frames,
                frame_notify,
            },
            session,
            inbound,
        ))
    }

    pub fn send_frame(&self, frame: Value) {
        let _ = self.server_tx.send(frame);
    }

    pub fn send_tool_call(&self, call_id: &str, name: &str, arguments: Value) {
        self.send_frame(json!({
            "event_type": "function_call",
            "call_id": call_id,
            "name": name,
            "arguments": arguments,
        }));
    }

    pub fn send_transcript(&self, id: &str, source: &str, text: &str) {
        self.send_frame(json!({
            "event_type": "output.transcript.delta",
            "transcript_id": id,
            "source": source,
            "text": text,
            "transcription_type": "final",
        }));
    }

    pub fn received_frames(&self) -> Vec<Value> {
        self.client_frames.lock().unwrap().clone()
    }

    pub async fn wait_for_tool_result(&self, call_id: &str, timeout: Duration) -> Option<Value> {
        let check = |v: &Value| {
            v.get("event_type").and_then(Value::as_str) == Some("function_result")
                && v.get("call_id").and_then(Value::as_str) == Some(call_id)
        };
        // Subscribe BEFORE scanning `client_frames` so we never miss a broadcast
        // arriving between the scan and the await.
        let mut rx = self.frame_notify.subscribe();
        if let Some(found) = self.client_frames.lock().unwrap().iter().find(|v| check(v)) {
            return Some(found.clone());
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return None;
            }
            match tokio::time::timeout(rem, rx.recv()).await {
                Ok(Ok(v)) if check(&v) => return Some(v),
                Ok(Ok(_)) => continue,
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    if let Some(found) =
                        self.client_frames.lock().unwrap().iter().find(|v| check(v))
                    {
                        return Some(found.clone());
                    }
                    continue;
                }
                _ => return None,
            }
        }
    }
}

struct SimCommandHandler {
    desktop: Arc<VirtualDesktopState>,
    mcp: McpHub,
    events_tx: broadcast::Sender<SimEvent>,
    handle_slot: Arc<Mutex<Option<TaskHandle>>>,
    live_connected: Arc<AtomicBool>,
    glide_enabled: Arc<AtomicBool>,
}

impl SimCommandHandler {
    fn emit_enriched_snapshot(&self, snap: &TaskSnapshot) {
        let mut enriched = snap.clone();
        enriched.api_key_configured = true;
        enriched.live_connected = !snap.standby && self.live_connected.load(Ordering::Acquire);
        enriched.live_model = Some("gemini-live-1 (sim)".into());
        let _ = self.events_tx.send(SimEvent::Snapshot {
            snapshot: Box::new(enriched),
        });
    }
}

fn glide_waypoints(start: Point, to: Point) -> Vec<Point> {
    let dx = to.x - start.x;
    let dy = to.y - start.y;
    let dist = dx.hypot(dy);
    if !dist.is_finite() || dist < 4.0 {
        return vec![to];
    }
    let steps = ((dist * 0.025).round() as usize).clamp(4, 14);
    let mut pts = Vec::with_capacity(steps);
    for i in 1..=steps {
        if i == steps {
            pts.push(to);
        } else {
            let t = i as f64 / steps as f64;
            let eased = 1.0 - (1.0 - t).powi(3);
            pts.push(Point {
                x: start.x + dx * eased,
                y: start.y + dy * eased,
            });
        }
    }
    pts
}

impl CommandHandler for SimCommandHandler {
    fn on_release_held_input(&self) {}

    fn on_dispatch(&self, proposal: Proposal, token: CancellationToken) {
        let desktop = Arc::clone(&self.desktop);
        let mcp = self.mcp.clone();
        let events_tx = self.events_tx.clone();
        let handle_slot = Arc::clone(&self.handle_slot);
        let glide_enabled = self.glide_enabled.load(Ordering::Acquire);

        tokio::spawn(async move {
            let Some(handle) = handle_slot.lock().unwrap().clone() else {
                return;
            };
            let epoch = proposal.epoch;
            let step_id = proposal.step_id.clone();
            let stale = || token.is_cancelled() || !handle.latch().allows(epoch);
            if stale() {
                return;
            }

            // 1. Guard batch validation (exact production check).
            if validate_batch(std::slice::from_ref(&proposal), epoch, proposal.revision).is_err() {
                handle.interrupt_now(InterruptReason::VerificationFailed);
                return;
            }

            // 1b. Non-pointer capability execution (OpenUrl, OpenApp, ClipboardWrite, RunCommand, InvokeTool).
            if matches!(
                proposal.action,
                ActionKind::OpenUrl { .. }
                    | ActionKind::OpenApp { .. }
                    | ActionKind::ClipboardWrite { .. }
                    | ActionKind::RunCommand { .. }
                    | ActionKind::InvokeTool { .. }
            ) {
                desktop.dispatched_log.lock().unwrap().push(proposal.clone());
                handle.send(Event::ActionDispatched {
                    epoch,
                    step_id: step_id.clone(),
                });
                let cap_result: Result<Value, String> = match &proposal.action {
                    ActionKind::OpenUrl { url } => {
                        desktop.opened_urls.lock().unwrap().push(url.clone());
                        let _ = events_tx.send(SimEvent::Protocol {
                            direction: "out".into(),
                            summary: format!("open_url -> {url}"),
                        });
                        Ok(json!({"opened_url": url}))
                    }
                    ActionKind::OpenApp { name } => {
                        desktop.opened_apps.lock().unwrap().push(name.clone());
                        let _ = events_tx.send(SimEvent::Protocol {
                            direction: "out".into(),
                            summary: format!("open_app -> {name}"),
                        });
                        Ok(json!({"opened_app": name}))
                    }
                    ActionKind::ClipboardWrite { text } => {
                        *desktop.clipboard_text.lock().unwrap() = text.clone();
                        let _ = events_tx.send(SimEvent::Protocol {
                            direction: "out".into(),
                            summary: format!("clipboard_write -> {} bytes", text.len()),
                        });
                        Ok(json!({"copied_bytes": text.len()}))
                    }
                    ActionKind::RunCommand { command, cwd } => {
                        let mut cmd = tokio::process::Command::new("/bin/sh");
                        cmd.args(["-c", command])
                            .stdout(std::process::Stdio::piped())
                            .stderr(std::process::Stdio::piped())
                            .kill_on_drop(true);
                        #[cfg(unix)]
                        {
                            cmd.process_group(0);
                        }
                        if let Some(dir) = cwd {
                            cmd.current_dir(dir);
                        }
                        let spawned = cmd.spawn().map_err(|e| e.to_string());
                        match spawned {
                            Ok(child) => {
                                let pgid = child.id();
                                let kill_pg = |pid: Option<u32>| {
                                    #[cfg(unix)]
                                    if let Some(id) = pid.filter(|&p| p > 1) {
                                        extern "C" {
                                            fn kill(pid: i32, sig: i32) -> i32;
                                        }
                                        unsafe {
                                            let _ = kill(-(id as i32), 9);
                                        }
                                    }
                                    #[cfg(not(unix))]
                                    let _ = pid;
                                };
                                let waited = tokio::select! {
                                    biased;
                                    _ = token.cancelled() => {
                                        kill_pg(pgid);
                                        let _ = events_tx.send(SimEvent::Protocol {
                                            direction: "guard".into(),
                                            summary: format!("Killed shell process group `{command}` on StopLatch/Esc"),
                                        });
                                        Err("command cancelled".to_string())
                                    }
                                    res = tokio::time::timeout(Duration::from_secs(15), child.wait_with_output()) => {
                                        match res {
                                            Ok(Ok(o)) => Ok(o),
                                            Ok(Err(e)) => {
                                                kill_pg(pgid);
                                                Err(e.to_string())
                                            }
                                            Err(_) => {
                                                kill_pg(pgid);
                                                Err("command timed out".to_string())
                                            }
                                        }
                                    }
                                };
                                match waited {
                                    Ok(o) if o.status.success() => {
                                        let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
                                        let preview: String = stdout.chars().take(120).collect();
                                        let _ = events_tx.send(SimEvent::Protocol {
                                            direction: "out".into(),
                                            summary: format!("shell `{command}` -> {preview}"),
                                        });
                                        Ok(json!({"exit_code": 0, "stdout": stdout}))
                                    }
                                    Ok(o) => Err(format!(
                                        "exit {}: {}",
                                        o.status.code().unwrap_or(-1),
                                        String::from_utf8_lossy(&o.stderr)
                                    )),
                                    Err(e) => Err(e),
                                }
                            }
                            Err(e) => Err(e),
                        }
                    }
                    ActionKind::InvokeTool {
                        server,
                        tool,
                        arguments,
                    } => {
                        let called = tokio::select! {
                            biased;
                            _ = token.cancelled() => Err("MCP tool call cancelled".to_string()),
                            r = mcp.call_tool(server, tool, arguments.clone()) => r.map_err(|e| e.to_string()),
                        };
                        match called {
                            Ok(res) if !res.is_error => {
                                let preview: String = res.text.chars().take(120).collect();
                                let _ = events_tx.send(SimEvent::Protocol {
                                    direction: "out".into(),
                                    summary: format!("MCP {server}/{tool} -> {preview}"),
                                });
                                Ok(json!({"server": server, "tool": tool, "text": res.text, "raw": res.raw}))
                            }
                            Ok(res) => Err(res.text),
                            Err(e) => Err(e),
                        }
                    }
                    _ => unreachable!(),
                };
                if stale() {
                    return;
                }
                match cap_result {
                    Ok(val) => {
                        desktop.step_outputs.lock().unwrap().insert(step_id.clone(), val);
                        handle.send(Event::ActionVerified {
                            epoch,
                            step_id,
                            summary: proposal.expected_result.clone(),
                            now_ms: now_ms(),
                        });
                    }
                    Err(err) => {
                        desktop
                            .step_outputs
                            .lock()
                            .unwrap()
                            .insert(step_id, json!({"error": err}));
                        handle.interrupt_now(InterruptReason::VerificationFailed);
                    }
                }
                return;
            }

            // 2. Secure Event Input guard before typing.
            if matches!(proposal.action, ActionKind::TypeText { .. })
                && desktop.secure_input.load(Ordering::Acquire)
            {
                handle.interrupt_now(InterruptReason::FocusLost);
                return;
            }

            // 3. Observation window occlusion & target-pixel shift guard.
            if desktop.window_occluded.load(Ordering::Acquire)
                || desktop.target_shifted.load(Ordering::Acquire)
            {
                let _ = events_tx.send(SimEvent::Protocol {
                    direction: "guard".into(),
                    summary: format!("Blocked `{step_id}`: target shifted / window occluded"),
                });
                handle.interrupt_now(InterruptReason::TargetShifted);
                return;
            }

            // 4. Smooth cubic ease-out cursor glide across the virtual display.
            let target_pt = match &proposal.action {
                ActionKind::Click { at }
                | ActionKind::DoubleClick { at }
                | ActionKind::Move { to: at } => Some(*at),
                ActionKind::Scroll { at: Some(at), .. } => Some(*at),
                _ => None,
            };
            if let Some(to) = target_pt {
                let start = *desktop.cursor.lock().unwrap();
                let pts = if glide_enabled {
                    glide_waypoints(start, to)
                } else {
                    vec![to]
                };
                for pt in pts {
                    if stale() {
                        return;
                    }
                    *desktop.cursor.lock().unwrap() = pt;
                    let _ = events_tx.send(SimEvent::Cursor {
                        cursor: CursorUpdate {
                            x: pt.x,
                            y: pt.y,
                            gliding: glide_enabled,
                            following: false,
                            origin_x: 0.0,
                            origin_y: 0.0,
                        },
                    });
                    if glide_enabled {
                        tokio::time::sleep(Duration::from_millis(16)).await;
                    }
                }
                let _ = events_tx.send(SimEvent::Cursor {
                    cursor: CursorUpdate {
                        x: to.x,
                        y: to.y,
                        gliding: false,
                        following: false,
                        origin_x: 0.0,
                        origin_y: 0.0,
                    },
                });
                handle.send(Event::SyncCursor(to));
            }

            if stale() {
                return;
            }

            desktop.dispatched_log.lock().unwrap().push(proposal.clone());
            handle.send(Event::ActionDispatched {
                epoch,
                step_id: step_id.clone(),
            });

            if desktop.auto_verify_dispatches.load(Ordering::Acquire) {
                let _ = events_tx.send(SimEvent::Dispatch {
                    step_id: step_id.clone(),
                    epoch,
                    label: proposal.label.clone(),
                    action: proposal.action.clone(),
                    effect: proposal.effect,
                });
                if !stale() {
                    handle.send(Event::ActionVerified {
                        epoch,
                        step_id,
                        summary: proposal.expected_result.clone(),
                        now_ms: now_ms(),
                    });
                }
            } else {
                // Wait for the browser virtual desktop to click the DOM target and report back.
                let (tx, rx) = oneshot::channel::<bool>();
                desktop
                    .pending_browser_acks
                    .lock()
                    .unwrap()
                    .insert(step_id.clone(), tx);
                let _ = events_tx.send(SimEvent::Dispatch {
                    step_id: step_id.clone(),
                    epoch,
                    label: proposal.label.clone(),
                    action: proposal.action.clone(),
                    effect: proposal.effect,
                });
                let ack = tokio::select! {
                    _ = token.cancelled() => None,
                    res = tokio::time::timeout(Duration::from_secs(5), rx) => res.ok().and_then(Result::ok),
                };
                desktop.pending_browser_acks.lock().unwrap().remove(&step_id);
                if stale() {
                    return;
                }
                match ack {
                    Some(true) => {
                        handle.send(Event::ActionVerified {
                            epoch,
                            step_id,
                            summary: proposal.expected_result.clone(),
                            now_ms: now_ms(),
                        });
                    }
                    Some(false) => {
                        handle.interrupt_now(InterruptReason::TargetShifted);
                    }
                    None => {}
                }
            }
        });
    }

    fn on_show_consent(&self, _request: ConsentRequest) {}
    fn on_dismiss_consent(&self) {}
    fn on_flush_audio(&self) {}
    fn on_start_live(&self) {
        self.live_connected.store(true, Ordering::Release);
    }
    fn on_stop_live(&self) {
        self.live_connected.store(false, Ordering::Release);
    }
    fn on_snapshot(&self, snapshot: &TaskSnapshot) {
        self.emit_enriched_snapshot(snapshot);
    }
}

/// Complete closed-loop GemDive test runtime wiring `TaskController`, `StopLatch`,
/// `LiveSession` (connected to `MockLivePeer`), and `VirtualDesktopState`.
pub struct SimRuntime {
    pub handle: TaskHandle,
    pub desktop: Arc<VirtualDesktopState>,
    pub mcp: McpHub,
    pub memory: MemoryStore,
    pub peer: Arc<MockLivePeer>,
    pub session: LiveSession,
    pub events_tx: broadcast::Sender<SimEvent>,
    live_connected: Arc<AtomicBool>,
    obs_seq: Arc<AtomicU64>,
}

impl SimRuntime {
    pub async fn start(auto_verify_dispatches: bool, glide_enabled: bool) -> Result<Self, String> {
        let latch = StopLatch::new();
        let desktop = Arc::new(VirtualDesktopState::new(auto_verify_dispatches));
        let mcp = McpHub::new();
        let memory = MemoryStore::open_in_memory().map_err(|e| e.to_string())?;
        let (events_tx, _) = broadcast::channel(256);
        let handle_slot: Arc<Mutex<Option<TaskHandle>>> = Arc::new(Mutex::new(None));
        let live_connected = Arc::new(AtomicBool::new(true));
        let glide_flag = Arc::new(AtomicBool::new(glide_enabled));

        let handler = Arc::new(SimCommandHandler {
            desktop: Arc::clone(&desktop),
            mcp: mcp.clone(),
            events_tx: events_tx.clone(),
            handle_slot: Arc::clone(&handle_slot),
            live_connected: Arc::clone(&live_connected),
            glide_enabled: glide_flag,
        });

        let handle = TaskController::spawn(true, latch, handler);
        *handle_slot.lock().unwrap() = Some(handle.clone());

        // Grant permissions by default in the virtual environment.
        handle.send(Event::UpdatePermissions(PermissionsState {
            accessibility: true,
            screen_recording: true,
            microphone: true,
        }));

        let (peer, session, inbound) = MockLivePeer::connect().await?;
        let peer = Arc::new(peer);
        let obs_seq = Arc::new(AtomicU64::new(1));

        // Spawn the real Live inbound -> TaskController -> LiveOutbound tool_result bridge.
        spawn_live_loop(
            handle.clone(),
            Arc::clone(&desktop),
            mcp.clone(),
            memory.clone(),
            session.clone(),
            inbound,
            events_tx.clone(),
            Arc::clone(&obs_seq),
        );

        Ok(Self {
            handle,
            desktop,
            mcp,
            memory,
            peer,
            session,
            events_tx,
            live_connected,
            obs_seq,
        })
    }

    pub async fn connect_mcp_server(
        &self,
        name: &str,
        command: &str,
        args: Vec<String>,
    ) -> Result<usize, String> {
        let cfg = McpServerConfig {
            command: command.into(),
            args,
            ..Default::default()
        };
        let tools = self
            .mcp
            .connect_server(name, &cfg)
            .await
            .map_err(|e| e.to_string())?;
        let _ = self.events_tx.send(SimEvent::Protocol {
            direction: "in".into(),
            summary: format!("MCP stdio `{name}` connected ({} tools promoted)", tools.len()),
        });
        Ok(tools.len())
    }

    pub async fn connect_mcp_http_server(
        &self,
        name: &str,
        url: &str,
        headers: HashMap<String, String>,
    ) -> Result<usize, String> {
        let cfg = McpServerConfig {
            url: Some(url.to_string()),
            headers,
            ..Default::default()
        };
        let tools = self
            .mcp
            .connect_server(name, &cfg)
            .await
            .map_err(|e| e.to_string())?;
        let _ = self.events_tx.send(SimEvent::Protocol {
            direction: "in".into(),
            summary: format!("MCP HTTP `{name}` connected ({} tools promoted)", tools.len()),
        });
        Ok(tools.len())
    }

    /// Returns the exact Gemini Live tool declarations that `build_create_payload`
    /// would advertise for this runtime, including dynamically promoted MCP tools.
    pub async fn live_tool_declarations(&self) -> Vec<Value> {
        let ext: Vec<ExternalTool> = self
            .mcp
            .list_tools()
            .await
            .into_iter()
            .map(|t| ExternalTool {
                server: t.server,
                name: t.name,
                description: t.description,
                input_schema: t.input_schema,
            })
            .collect();
        gemdive_tool_declarations_with_external(&ext)
    }

    pub fn enriched_snapshot(&self) -> TaskSnapshot {
        let mut snap = self.handle.snapshot();
        snap.api_key_configured = true;
        snap.live_connected = !snap.standby && self.live_connected.load(Ordering::Acquire);
        snap.live_model = Some("gemini-live-1 (sim)".into());
        snap
    }

    pub fn ack_browser_dispatch(&self, step_id: &str, ok: bool) -> bool {
        if let Some(tx) = self
            .desktop
            .pending_browser_acks
            .lock()
            .unwrap()
            .remove(step_id)
        {
            let _ = tx.send(ok);
            true
        } else {
            false
        }
    }

    /// Handles the exact Tauri IPC commands invoked by `ui/src/bridge.ts`.
    pub fn invoke_tauri(&self, cmd: &str, args: &Value) -> Value {
        match cmd {
            "get_snapshot" => serde_json::to_value(self.enriched_snapshot()).unwrap_or(Value::Null),
            "set_mode" => {
                if let Some(m) = args.get("mode").and_then(Value::as_str) {
                    let mode = match m {
                        "talk" => Some(Mode::Talk),
                        "watch" => Some(Mode::Watch),
                        "do" => Some(Mode::Do),
                        _ => None,
                    };
                    if let Some(mode) = mode {
                        self.handle.send(Event::SetMode(mode));
                    }
                }
                Value::Null
            }
            "toggle_standby" => {
                self.handle.send(Event::ToggleStandby);
                Value::Null
            }
            "pause_run" => {
                self.handle.interrupt_now(InterruptReason::PauseButton);
                Value::Null
            }
            "stop_run" => {
                self.handle.interrupt_now(InterruptReason::StopButton);
                Value::Null
            }
            "approve_brief" => {
                let rev = args.get("revision").and_then(Value::as_u64).unwrap_or(0);
                let session = args.get("session").and_then(Value::as_bool).unwrap_or(false);
                if session {
                    self.handle.send(Event::ApproveSession { revision: rev });
                } else {
                    self.handle.send(Event::ApproveBrief { revision: rev });
                }
                Value::Null
            }
            "resume_run" => {
                self.handle.send(Event::Resume);
                Value::Null
            }
            "decide_consent" => {
                let request_id = args
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let approved = args.get("approved").and_then(Value::as_bool).unwrap_or(false);
                let channel = match args.get("channel").and_then(Value::as_str) {
                    Some("key") => ApprovalChannel::Key,
                    Some("voice") => ApprovalChannel::Voice,
                    _ => ApprovalChannel::Click,
                };
                self.handle.send(Event::ConsentDecision {
                    request_id,
                    approved,
                    channel,
                    now_ms: now_ms(),
                });
                Value::Null
            }
            "overlay_capture_rect" => {
                json!([0.0, 0.0, VIRTUAL_DISPLAY_WIDTH, VIRTUAL_DISPLAY_HEIGHT])
            }
            "get_app_version" => json!(concat!(env!("CARGO_PKG_VERSION"), "-sim")),
            "has_api_key" => json!(true),
            "set_dock_size" | "set_tray_height" | "set_dock_pinned" | "dismiss_dock"
            | "refresh_permissions" | "open_settings" | "open_onboarding" => Value::Null,
            _ => Value::Null,
        }
    }

    pub fn emit_scenario(&self, name: &str, status: &str, detail: &str) {
        let _ = self.events_tx.send(SimEvent::Scenario {
            name: name.into(),
            status: status.into(),
            detail: detail.into(),
        });
    }

    pub fn current_observation_id(&self) -> String {
        let epoch = self.handle.snapshot().epoch;
        let seq = self.obs_seq.load(Ordering::Acquire);
        format!("shared-{epoch}-{seq}")
    }

    pub fn bump_observation_id(&self) -> String {
        let epoch = self.handle.snapshot().epoch;
        let seq = self.obs_seq.fetch_add(1, Ordering::AcqRel) + 1;
        format!("shared-{epoch}-{seq}")
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_live_loop(
    handle: TaskHandle,
    desktop: Arc<VirtualDesktopState>,
    mcp: McpHub,
    memory: MemoryStore,
    session: LiveSession,
    mut inbound: mpsc::UnboundedReceiver<LiveInbound>,
    events_tx: broadcast::Sender<SimEvent>,
    obs_seq: Arc<AtomicU64>,
) {
    tokio::spawn(async move {
        while let Some(ev) = inbound.recv().await {
            match ev {
                LiveInbound::UserTranscript { text, .. } => {
                    handle.send(Event::SetTranscript(Some(format!("You: {text}"))));
                }
                LiveInbound::ModelTranscript { text, .. } => {
                    handle.send(Event::SetTranscript(Some(format!("Gem: {text}"))));
                }
                LiveInbound::ToolCall {
                    call_id,
                    name,
                    arguments,
                } => {
                    let log_msg = format!("tool_call {name}({arguments})");
                    desktop
                        .protocol_log
                        .lock()
                        .unwrap()
                        .push(("in".into(), log_msg.clone()));
                    let _ = events_tx.send(SimEvent::Protocol {
                        direction: "in".into(),
                        summary: log_msg,
                    });

                    let h = handle.clone();
                    let d = Arc::clone(&desktop);
                    let m = mcp.clone();
                    let mem = memory.clone();
                    let s = session.clone();
                    let ev_tx = events_tx.clone();
                    let obs = Arc::clone(&obs_seq);
                    tokio::spawn(async move {
                        let output =
                            execute_live_tool(&h, &d, &m, &mem, &obs, &call_id, &name, &arguments)
                                .await;
                        let is_error = output.get("ok") == Some(&Value::Bool(false));
                        let out_msg = format!("tool_result {name} -> {output}");
                        d.protocol_log
                            .lock()
                            .unwrap()
                            .push(("out".into(), out_msg.clone()));
                        let _ = ev_tx.send(SimEvent::Protocol {
                            direction: "out".into(),
                            summary: out_msg,
                        });
                        let _ = s
                            .send(LiveOutbound::ToolResult {
                                call_id,
                                name,
                                output,
                                is_error,
                            })
                            .await;
                    });
                }
                _ => {}
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn execute_live_tool(
    handle: &TaskHandle,
    desktop: &Arc<VirtualDesktopState>,
    mcp: &McpHub,
    memory: &MemoryStore,
    obs_seq: &Arc<AtomicU64>,
    call_id: &str,
    name: &str,
    args: &Value,
) -> Value {
    let snap = handle.snapshot();
    match name {
        "list_mcp_tools" => {
            let tools = mcp.list_tools().await;
            json!({
                "ok": true,
                "count": tools.len(),
                "tools": tools,
            })
        }
        "list_ui_elements" => {
            if snap.standby || snap.mode == Mode::Talk || !snap.permissions.accessibility {
                return json!({"ok": false, "error": "UI element inspection unavailable"});
            }
            let elems = desktop.ui_elements.lock().unwrap().clone();
            handle.send(Event::SetElementMarkers(elems.clone()));
            json!({
                "ok": true,
                "count": elems.len(),
                "elements": elems,
            })
        }
        "click_element" => {
            if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                return json!({"ok": false, "error": "gate closed"});
            }
            let elems = desktop.ui_elements.lock().unwrap().clone();
            let chosen = args
                .get("element_id")
                .and_then(Value::as_u64)
                .and_then(|id| elems.iter().find(|e| e.id as u64 == id))
                .or_else(|| {
                    let wanted = args.get("label").and_then(Value::as_str)?.to_ascii_lowercase();
                    elems
                        .iter()
                        .find(|e| e.label.to_ascii_lowercase().contains(&wanted))
                })
                .cloned();
            let Some(el) = chosen else {
                return json!({"ok": false, "error": "element not found"});
            };
            let step_id = args
                .get("step_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("el-{call_id}"));
            let effect: EffectKind = args
                .get("effect")
                .and_then(Value::as_str)
                .and_then(|e| serde_json::from_value(Value::String(e.to_ascii_lowercase())).ok())
                .unwrap_or(EffectKind::Navigate);
            let proposal = Proposal {
                task_id: snap
                    .active_brief
                    .as_ref()
                    .map(|b| b.task_id.clone())
                    .unwrap_or_else(|| "sim".into()),
                revision: snap.revision,
                epoch: snap.epoch,
                step_id: step_id.clone(),
                observation_id: format!("ax-el-{}", snap.epoch),
                label: format!("Click #{} “{}”", el.id, el.label),
                target: Some(el.rect),
                action: ActionKind::Click {
                    at: el.rect.center(),
                },
                effect,
                expected_result: args
                    .get("expected_result")
                    .and_then(Value::as_str)
                    .unwrap_or("Control activated")
                    .into(),
            };
            submit_and_await_step(handle, desktop, obs_seq, proposal, "Semantic UI Element").await
        }
        "clipboard" => match args.get("operation").and_then(Value::as_str) {
            Some("read") => {
                if snap.standby || snap.mode == Mode::Talk {
                    return json!({"ok": false, "error": "Clipboard read unavailable in Talk"});
                }
                json!({"ok": true, "text": desktop.clipboard_text.lock().unwrap().clone()})
            }
            Some("write") => {
                if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                    return json!({"ok": false, "error": "gate closed"});
                }
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let proposal = Proposal {
                    task_id: snap
                        .active_brief
                        .as_ref()
                        .map(|b| b.task_id.clone())
                        .unwrap_or_else(|| "sim".into()),
                    revision: snap.revision,
                    epoch: snap.epoch,
                    step_id: format!("clip-{call_id}"),
                    observation_id: format!("cap-{}", snap.epoch),
                    label: "Copy text to clipboard".into(),
                    target: None,
                    action: ActionKind::ClipboardWrite { text },
                    effect: EffectKind::Edit,
                    expected_result: "Clipboard updated".into(),
                };
                submit_and_await_step(handle, desktop, obs_seq, proposal, "Clipboard").await
            }
            _ => json!({"ok": false, "error": "operation must be read or write"}),
        },
        "open_app" | "open_url" | "run_command" | "invoke_mcp_tool" => {
            if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                return json!({"ok": false, "error": "gate closed"});
            }
            let (action, label, context, expected_result, effect) = match name {
                "open_app" => {
                    let app_name = args
                        .get("name")
                        .or_else(|| args.get("app"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if app_name.is_empty() {
                        return json!({"ok": false, "error": "open_app requires name"});
                    }
                    let exp = args
                        .get("expected_result")
                        .and_then(Value::as_str)
                        .unwrap_or("Opened app")
                        .to_string();
                    (
                        ActionKind::OpenApp {
                            name: app_name.clone(),
                        },
                        format!("Open {app_name}"),
                        "macOS Application".to_string(),
                        exp,
                        EffectKind::Navigate,
                    )
                }
                "open_url" => {
                    let url = args
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if !gemdive_core::guard::is_safe_http_url(&url) {
                        return json!({"ok": false, "error": "Only valid http:// or https:// URLs are allowed"});
                    }
                    let exp = args
                        .get("expected_result")
                        .and_then(Value::as_str)
                        .unwrap_or("Opened URL")
                        .to_string();
                    (
                        ActionKind::OpenUrl { url: url.clone() },
                        format!("Open {url}"),
                        "Default Browser".to_string(),
                        exp,
                        EffectKind::Navigate,
                    )
                }
                "run_command" => {
                    let command = args
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let cwd = args.get("cwd").and_then(Value::as_str).map(ToString::to_string);
                    let label = args
                        .get("label")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("Run `{command}`"));
                    let exp = args
                        .get("expected_result")
                        .and_then(Value::as_str)
                        .unwrap_or("Command completed")
                        .to_string();
                    let declared: EffectKind = args
                        .get("effect")
                        .and_then(Value::as_str)
                        .and_then(|e| serde_json::from_value(Value::String(e.to_ascii_lowercase())).ok())
                        .unwrap_or(EffectKind::Read);
                    (
                        ActionKind::RunCommand { command, cwd },
                        label,
                        "Local Shell".to_string(),
                        exp,
                        declared,
                    )
                }
                _ => {
                    let server = args
                        .get("server")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let tool = args
                        .get("tool")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let tool_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    let label = args
                        .get("label")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("MCP {server}/{tool}"));
                    let exp = args
                        .get("expected_result")
                        .and_then(Value::as_str)
                        .unwrap_or("Tool completed")
                        .to_string();
                    let declared: EffectKind = args
                        .get("effect")
                        .and_then(Value::as_str)
                        .and_then(|e| serde_json::from_value(Value::String(e.to_ascii_lowercase())).ok())
                        .unwrap_or(EffectKind::Read);
                    (
                        ActionKind::InvokeTool {
                            server: server.clone(),
                            tool: tool.clone(),
                            arguments: tool_args,
                        },
                        label,
                        format!("MCP · {server}"),
                        exp,
                        declared,
                    )
                }
            };
            let step_id = args
                .get("step_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("cap-{call_id}"));
            let proposal = Proposal {
                task_id: snap
                    .active_brief
                    .as_ref()
                    .map(|b| b.task_id.clone())
                    .unwrap_or_else(|| "sim".into()),
                revision: snap.revision,
                epoch: snap.epoch,
                step_id,
                observation_id: format!("cap-{}", snap.epoch),
                label,
                target: None,
                action,
                effect,
                expected_result,
            };
            submit_and_await_step(handle, desktop, obs_seq, proposal, &context).await
        }
        "get_status" => {
            let seq = obs_seq.load(Ordering::Acquire);
            let obs_id = if snap.mode == Mode::Talk || snap.standby {
                Value::Null
            } else {
                Value::String(format!("shared-{}-{seq}", snap.epoch))
            };
            json!({
                "ok": true,
                "mode": snap.mode,
                "phase": snap.phase,
                "standby": snap.standby,
                "epoch": snap.epoch,
                "revision": snap.revision,
                "gate_open": snap.gate_open,
                "observation_id": obs_id,
                "completed_steps": snap.completed_steps,
            })
        }
        "set_mode" => {
            let mode = match args.get("mode").and_then(Value::as_str) {
                Some("talk") => Some(Mode::Talk),
                Some("watch") => Some(Mode::Watch),
                Some("do") => Some(Mode::Do),
                _ => None,
            };
            let Some(mode) = mode else {
                return json!({"ok": false, "error": "unknown mode"});
            };
            let mut rx = handle.subscribe();
            handle.send(Event::SetMode(mode));
            let _ = tokio::time::timeout(
                Duration::from_secs(1),
                rx.wait_for(|s| s.mode == mode && !s.standby),
            )
            .await;
            json!({"ok": true, "mode": mode})
        }
        "inspect" | "working_notes"
            if snap.standby
                || snap.mode == Mode::Talk
                || !snap.permissions.screen_recording
                || desktop.secure_input.load(Ordering::Acquire) =>
        {
            json!({"ok": false, "error": "screen sharing unavailable"})
        }
        "inspect" => {
            json!({"ok": true, "width": 256, "height": 256})
        }
        "working_notes" => {
            let mut notes = desktop.working_notes.lock().unwrap();
            let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
            match args.get("operation").and_then(Value::as_str) {
                Some("read") => json!({"ok": true, "untrusted_observations": *notes}),
                Some("append") => {
                    notes.push_str(text);
                    notes.push('\n');
                    json!({"ok": true})
                }
                Some("rewrite") => {
                    *notes = format!("{text}\n");
                    json!({"ok": true})
                }
                _ => json!({"ok": false}),
            }
        }
        "propose_task" => {
            if snap.standby || snap.phase == TaskPhase::Paused || snap.pending_consent.is_some() {
                return json!({"ok": false, "error": "wait for current review or pause"});
            }
            let rev = snap.revision + 1;
            let brief = TaskBrief {
                task_id: args
                    .get("task_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("sim-task-{rev}")),
                revision: rev,
                goal: args
                    .get("goal")
                    .and_then(Value::as_str)
                    .unwrap_or("Simulated task")
                    .into(),
                allowed_apps: args
                    .get("allowed_apps")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                prohibited: args
                    .get("prohibited")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                success_check: args
                    .get("success_check")
                    .and_then(Value::as_str)
                    .unwrap_or("Visible confirmation")
                    .into(),
            };
            let mut rx = handle.subscribe();
            handle.send(Event::StartTask { brief });
            // Wait until approved, cancelled, or superseded.
            let res = tokio::time::timeout(Duration::from_secs(15), async {
                rx.wait_for(|s| {
                    s.revision > rev
                        || s.standby
                        || matches!(s.phase, TaskPhase::Stopped | TaskPhase::Paused)
                        || (s.revision == rev && s.phase == TaskPhase::Running && s.gate_open)
                })
                .await
                .ok()
                .map(|s| s.clone())
            })
            .await
            .ok()
            .flatten();
            match res {
                Some(s) if s.revision == rev && s.phase == TaskPhase::Running && s.gate_open => {
                    json!({
                        "ok": true,
                        "revision": s.revision,
                        "epoch": s.epoch,
                        "session_approved": s.session_approved,
                    })
                }
                _ => json!({"ok": false, "error": "task not approved"}),
            }
        }
        "request_step" => {
            if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                return json!({"ok": false, "error": "gate closed"});
            }
            let step_id = args
                .get("step_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("step-{call_id}"));
            let label = args
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("Click target")
                .to_string();
            let effect: EffectKind = args
                .get("effect")
                .and_then(Value::as_str)
                .and_then(|e| serde_json::from_value(Value::String(e.to_ascii_lowercase())).ok())
                .unwrap_or(EffectKind::Navigate);
            let expected_result = args
                .get("expected_result")
                .and_then(Value::as_str)
                .unwrap_or("Updated")
                .to_string();
            let action = parse_sim_action(args);
            let target = match &action {
                ActionKind::Click { at } | ActionKind::DoubleClick { at } => Some(Rect {
                    x: (at.x - 28.0).max(0.0),
                    y: (at.y - 28.0).max(0.0),
                    width: 56.0,
                    height: 56.0,
                }),
                _ => None,
            };
            let obs_id = args
                .get("observation_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("shared-{}-{}", snap.epoch, obs_seq.load(Ordering::Acquire)));

            let proposal = Proposal {
                task_id: snap
                    .active_brief
                    .as_ref()
                    .map(|b| b.task_id.clone())
                    .unwrap_or_else(|| "sim".into()),
                revision: snap.revision,
                epoch: snap.epoch,
                step_id: step_id.clone(),
                observation_id: obs_id,
                label,
                target,
                action,
                effect,
                expected_result,
            };

            let target_epoch = snap.epoch;
            let mut rx = handle.subscribe();
            handle.send(Event::SubmitProposal {
                proposal,
                now_ms: now_ms(),
                target_context: args
                    .get("target_context")
                    .and_then(Value::as_str)
                    .unwrap_or("GemDive Arena")
                    .into(),
            });

            let settled = tokio::time::timeout(Duration::from_secs(15), async {
                rx.wait_for(|s| {
                    s.acknowledged.iter().any(|id| id == &step_id)
                        || s.epoch != target_epoch
                        || s.standby
                        || matches!(s.phase, TaskPhase::Paused | TaskPhase::Stopped)
                })
                .await
                .ok()
                .map(|s| s.clone())
            })
            .await
            .ok()
            .flatten();

            match settled {
                Some(s) if s.acknowledged.iter().any(|id| id == &step_id) => {
                    obs_seq.fetch_add(1, Ordering::AcqRel);
                    json!({
                        "ok": true,
                        "verified": true,
                        "step_id": step_id,
                        "completed_steps": s.completed_steps,
                    })
                }
                Some(s) => json!({
                    "ok": false,
                    "step_id": step_id,
                    "error": s.last_interrupt.map(|r| r.pill_label()).unwrap_or("interrupted"),
                }),
                None => json!({"ok": false, "error": "timeout"}),
            }
        }
        "finish_task" => {
            if !snap.gate_open || snap.executing || snap.active_brief.is_none() {
                return json!({"ok": false, "error": "cannot finish now"});
            }
            let epoch = snap.epoch;
            handle.send(Event::BeginVerification {
                epoch,
                completed: snap.completed_steps,
            });
            // Independent post-task visual verification check.
            let mut rx = handle.subscribe();
            let _ = tokio::time::timeout(
                Duration::from_secs(1),
                rx.wait_for(|s| !s.gate_open || s.epoch != epoch),
            )
            .await;

            if desktop.verification_succeeds.load(Ordering::Acquire) {
                handle.send(Event::TaskCompleted { epoch });
                let verified = tokio::time::timeout(
                    Duration::from_secs(1),
                    rx.wait_for(|s| s.phase == TaskPhase::Verified || s.epoch != epoch),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .is_some_and(|s| s.phase == TaskPhase::Verified);
                if verified {
                    json!({"ok": true, "verified": true})
                } else {
                    json!({"ok": false, "verified": false, "error": "task verification interrupted"})
                }
            } else {
                handle.interrupt_now(InterruptReason::VerificationFailed);
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    rx.wait_for(|s| s.phase == TaskPhase::Paused),
                )
                .await;
                json!({
                    "ok": false,
                    "verified": false,
                    "error": "independent verifier could not confirm goal on screen",
                })
            }
        }
        "read_screen_text" => {
            if snap.standby
                || snap.mode == Mode::Talk
                || !snap.permissions.screen_recording
                || desktop.secure_input.load(Ordering::Acquire)
            {
                return json!({"ok": false, "error": "screen OCR unavailable in Talk mode"});
            }
            let lines = desktop.screen_ocr_lines.lock().unwrap().clone();
            let text = lines.join("\n");
            json!({"ok": true, "lines": lines, "text": text})
        }
        "memory" => match args.get("operation").and_then(Value::as_str) {
            Some("save") => {
                let key = args.get("key").and_then(Value::as_str).unwrap_or_default();
                let value = args.get("value").and_then(Value::as_str).unwrap_or_default();
                let tags: Vec<String> = args
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect())
                    .unwrap_or_default();
                match memory.save_memory(key, value, &tags, now_ms()) {
                    Ok(entry) => json!({"ok": true, "entry": entry}),
                    Err(err) => json!({"ok": false, "error": err.to_string()}),
                }
            }
            Some("recall") => {
                let query = args.get("query").and_then(Value::as_str).unwrap_or_default();
                match memory.recall_memory(query, 20) {
                    Ok(entries) => json!({"ok": true, "count": entries.len(), "entries": entries}),
                    Err(err) => json!({"ok": false, "error": err.to_string()}),
                }
            }
            Some("list") => match memory.list_memories(50) {
                Ok(entries) => json!({"ok": true, "count": entries.len(), "entries": entries}),
                Err(err) => json!({"ok": false, "error": err.to_string()}),
            },
            Some("delete") => {
                let key = args.get("key").and_then(Value::as_str).unwrap_or_default();
                match memory.delete_memory(key) {
                    Ok(deleted) => json!({"ok": true, "deleted": deleted}),
                    Err(err) => json!({"ok": false, "error": err.to_string()}),
                }
            }
            _ => json!({"ok": false, "error": "operation must be save, recall, list, or delete"}),
        },
        "skills" => match args.get("operation").and_then(Value::as_str) {
            Some("save") => {
                let sk_name = args.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                let description = args.get("description").and_then(Value::as_str).unwrap_or_default().to_string();
                let params: Vec<String> = args
                    .get("params")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect())
                    .unwrap_or_default();
                let steps = match args
                    .get("steps")
                    .ok_or_else(|| "missing steps".to_string())
                    .and_then(|v| parse_step_templates(v).map_err(|e| e.to_string()))
                {
                    Ok(s) => s,
                    Err(err) => return json!({"ok": false, "error": err}),
                };
                let skill = SavedSkill {
                    name: sk_name,
                    description,
                    params,
                    steps,
                    updated_at_ms: now_ms(),
                };
                match memory.save_skill(&skill) {
                    Ok(saved) => json!({"ok": true, "skill": saved}),
                    Err(err) => json!({"ok": false, "error": err.to_string()}),
                }
            }
            Some("list") => match memory.list_skills(50) {
                Ok(skills) => json!({"ok": true, "count": skills.len(), "skills": skills}),
                Err(err) => json!({"ok": false, "error": err.to_string()}),
            },
            Some("delete") => {
                let sk_name = args.get("name").and_then(Value::as_str).unwrap_or_default();
                match memory.delete_skill(sk_name) {
                    Ok(deleted) => json!({"ok": true, "deleted": deleted}),
                    Err(err) => json!({"ok": false, "error": err.to_string()}),
                }
            }
            _ => json!({"ok": false, "error": "operation must be save, list, or delete"}),
        },
        "execute_batch" | "run_skill" => {
            if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                return json!({"ok": false, "error": "gate closed"});
            }
            if snap.executing || snap.queued_steps > 0 || snap.pending_consent.is_some() {
                return json!({"ok": false, "error": "Another action or batch is already in progress; wait for it to finish"});
            }
            let elems = desktop.ui_elements.lock().unwrap().clone();
            let task_id = snap
                .active_brief
                .as_ref()
                .map(|b| b.task_id.clone())
                .unwrap_or_else(|| "sim".into());
            let obs_id = format!("batch-{}", snap.epoch);
            let prefix = format!("batch-{call_id}");
            let ctx = BatchCompileContext {
                task_id: &task_id,
                revision: snap.revision,
                epoch: snap.epoch,
                observation_id: &obs_id,
                step_prefix: &prefix,
                display_crop: Some(Rect {
                    x: 0.0,
                    y: 0.0,
                    width: VIRTUAL_DISPLAY_WIDTH,
                    height: VIRTUAL_DISPLAY_HEIGHT,
                }),
                ui_elements: &elems,
            };
            let (proposals, context_label) = if name == "execute_batch" {
                let Some(raw_steps) = args.get("steps") else {
                    return json!({"ok": false, "error": "execute_batch requires steps"});
                };
                let templates = match parse_step_templates(raw_steps) {
                    Ok(t) => t,
                    Err(err) => return json!({"ok": false, "error": err.to_string()}),
                };
                match compile_batch_steps(&templates, &HashMap::new(), &ctx) {
                    Ok(p) => (p, "Compound Batch".to_string()),
                    Err(err) => return json!({"ok": false, "error": err.to_string()}),
                }
            } else {
                let skill_name = args.get("name").and_then(Value::as_str).unwrap_or_default();
                let skill = match memory.get_skill(skill_name) {
                    Ok(Some(s)) => s,
                    Ok(None) => return json!({"ok": false, "error": format!("skill `{skill_name}` not found")}),
                    Err(err) => return json!({"ok": false, "error": err.to_string()}),
                };
                let mut params = HashMap::new();
                if let Some(obj) = args.get("params").and_then(Value::as_object) {
                    for (k, v) in obj {
                        let s = v.as_str().map(ToString::to_string).unwrap_or_else(|| v.to_string());
                        params.insert(k.clone(), s);
                    }
                }
                match compile_skill_batch(&skill, &params, &ctx) {
                    Ok(p) => (p, format!("Skill · {skill_name}")),
                    Err(err) => return json!({"ok": false, "error": err.to_string()}),
                }
            };
            submit_and_await_batch(handle, desktop, obs_seq, proposals, &context_label).await
        }
        other if other.starts_with("mcp__") => {
            if !snap.gate_open || snap.phase != TaskPhase::Running || snap.mode != Mode::Do {
                return json!({"ok": false, "error": "gate closed"});
            }
            let tools = mcp.list_tools().await;
            let resolved = tools
                .iter()
                .find(|t| encode_mcp_tool_name(&t.server, &t.name) == other)
                .map(|t| (t.server.clone(), t.name.clone()))
                .or_else(|| parse_mcp_tool_name(other));
            let Some((server, tool)) = resolved else {
                return json!({"ok": false, "error": format!("MCP tool `{other}` not found")});
            };
            let step_id = format!("mcp-{call_id}");
            let proposal = Proposal {
                task_id: snap
                    .active_brief
                    .as_ref()
                    .map(|b| b.task_id.clone())
                    .unwrap_or_else(|| "sim".into()),
                revision: snap.revision,
                epoch: snap.epoch,
                step_id,
                observation_id: format!("cap-{}", snap.epoch),
                label: format!("MCP {server}/{tool}"),
                target: None,
                action: ActionKind::InvokeTool {
                    server: server.clone(),
                    tool: tool.clone(),
                    arguments: args.clone(),
                },
                effect: gemdive_core::guard::classify_mcp_tool(&server, &tool),
                expected_result: format!("Invoke {server}/{tool}"),
            };
            submit_and_await_step(handle, desktop, obs_seq, proposal, &format!("MCP · {server}")).await
        }
        _ => json!({"ok": false, "error": format!("unknown tool {name}")}),
    }
}

async fn submit_and_await_step(
    handle: &TaskHandle,
    desktop: &Arc<VirtualDesktopState>,
    obs_seq: &Arc<AtomicU64>,
    proposal: Proposal,
    target_context: &str,
) -> Value {
    let target_epoch = proposal.epoch;
    let step_id = proposal.step_id.clone();
    let mut rx = handle.subscribe();
    handle.send(Event::SubmitProposal {
        proposal,
        now_ms: now_ms(),
        target_context: target_context.into(),
    });
    let settled = tokio::time::timeout(Duration::from_secs(15), async {
        rx.wait_for(|s| {
            s.acknowledged.iter().any(|id| id == &step_id)
                || s.epoch != target_epoch
                || s.standby
                || matches!(s.phase, TaskPhase::Paused | TaskPhase::Stopped)
        })
        .await
        .ok()
        .map(|s| s.clone())
    })
    .await
    .ok()
    .flatten();

    let extra = desktop.step_outputs.lock().unwrap().remove(&step_id);
    match settled {
        Some(s) if s.acknowledged.iter().any(|id| id == &step_id) => {
            obs_seq.fetch_add(1, Ordering::AcqRel);
            let mut out = json!({
                "ok": true,
                "verified": true,
                "step_id": step_id,
                "completed_steps": s.completed_steps,
            });
            if let Some(payload) = extra {
                out["output"] = payload;
            }
            out
        }
        Some(s) => json!({
            "ok": false,
            "step_id": step_id,
            "error": s.last_interrupt.map(|r| r.pill_label()).unwrap_or("interrupted"),
            "output": extra,
        }),
        None => json!({"ok": false, "error": "timeout"}),
    }
}

async fn submit_and_await_batch(
    handle: &TaskHandle,
    desktop: &Arc<VirtualDesktopState>,
    obs_seq: &Arc<AtomicU64>,
    proposals: Vec<Proposal>,
    target_context: &str,
) -> Value {
    let Some(first) = proposals.first() else {
        return json!({"ok": false, "error": "empty batch"});
    };
    let target_epoch = first.epoch;
    let step_ids: Vec<String> = proposals.iter().map(|p| p.step_id.clone()).collect();
    let mut rx = handle.subscribe();
    handle.send(Event::SubmitBatch {
        proposals,
        now_ms: now_ms(),
        target_context: target_context.into(),
    });
    let settled = tokio::time::timeout(Duration::from_secs(20), async {
        rx.wait_for(|s| {
            (s.epoch == target_epoch && step_ids.iter().all(|id| s.acknowledged.contains(id)))
                || s.epoch != target_epoch
                || s.standby
                || matches!(s.phase, TaskPhase::Paused | TaskPhase::Stopped)
        })
        .await
        .ok()
        .map(|s| s.clone())
    })
    .await
    .ok()
    .flatten();

    let mut outputs = serde_json::Map::new();
    {
        let mut map = desktop.step_outputs.lock().unwrap();
        for sid in &step_ids {
            if let Some(v) = map.remove(sid) {
                outputs.insert(sid.clone(), v);
            }
        }
    }

    match settled {
        Some(s) if s.epoch == target_epoch && step_ids.iter().all(|id| s.acknowledged.contains(id)) => {
            obs_seq.fetch_add(1, Ordering::AcqRel);
            json!({
                "ok": true,
                "verified": true,
                "steps_completed": step_ids.len(),
                "step_ids": step_ids,
                "completed_steps": s.completed_steps,
                "outputs": outputs,
            })
        }
        Some(s) => {
            let done = step_ids
                .iter()
                .filter(|id| s.acknowledged.contains(id))
                .count();
            json!({
                "ok": false,
                "steps_completed": done,
                "steps_total": step_ids.len(),
                "error": s.last_interrupt.map(|r| r.pill_label()).unwrap_or("interrupted"),
                "outputs": outputs,
            })
        }
        None => json!({"ok": false, "error": "batch timeout"}),
    }
}

fn parse_sim_action(args: &Value) -> ActionKind {
    let ty = args
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("click");
    match ty {
        "type_text" => ActionKind::TypeText {
            text: args
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("test")
                .into(),
        },
        "scroll" => ActionKind::Scroll {
            dx: args.get("dx").and_then(Value::as_i64).unwrap_or(0) as i32,
            dy: args.get("dy").and_then(Value::as_i64).unwrap_or(-200) as i32,
            at: None,
        },
        "key_chord" => ActionKind::KeyChord {
            key: args
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("enter")
                .into(),
            modifiers: vec![],
        },
        _ => {
            // Support direct pixel coordinates (`px`, `py`) or 0..1000 normalized (`x`, `y`).
            let (x, y) = if let (Some(px), Some(py)) = (
                args.get("px").and_then(Value::as_f64),
                args.get("py").and_then(Value::as_f64),
            ) {
                (px, py)
            } else {
                let nx = args.get("x").and_then(Value::as_f64).unwrap_or(500.0);
                let ny = args.get("y").and_then(Value::as_f64).unwrap_or(500.0);
                (
                    (nx / 1000.0) * VIRTUAL_DISPLAY_WIDTH,
                    (ny / 1000.0) * VIRTUAL_DISPLAY_HEIGHT,
                )
            };
            ActionKind::Click {
                at: Point { x, y },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn full_loop_live_ws_propose_approve_click_and_verify() {
        let rt = SimRuntime::start(true, false).await.unwrap();
        rt.handle.send(Event::SetMode(Mode::Do));

        let mut rx = rt.handle.subscribe();
        rx.wait_for(|s| s.mode == Mode::Do && !s.standby)
            .await
            .unwrap();

        // 1. Model proposes a task over the real Live WebSocket wire protocol.
        rt.peer.send_tool_call(
            "call-propose",
            "propose_task",
            json!({
                "goal": "Click all 3 Speed Grid targets",
                "allowed_apps": ["GemDive Arena"],
                "prohibited": ["pay", "delete"],
                "success_check": "3 / 10 hits visible"
            }),
        );

        rx.wait_for(|s| s.phase == TaskPhase::Ready && s.active_brief.is_some())
            .await
            .unwrap();
        let rev = rt.handle.snapshot().revision;

        // 2. User approves the brief through the exact Tauri IPC command.
        rt.invoke_tauri("approve_brief", &json!({"revision": rev}));
        let propose_res = rt
            .peer
            .wait_for_tool_result("call-propose", Duration::from_secs(2))
            .await
            .expect("propose_task tool_result");
        assert_eq!(propose_res["result"]["ok"], true);

        // 3. Model queries get_status and executes 3 steps.
        rt.peer.send_tool_call("call-status", "get_status", json!({}));
        let status_res = rt
            .peer
            .wait_for_tool_result("call-status", Duration::from_secs(2))
            .await
            .expect("get_status tool_result");
        let obs_id = status_res["result"]["observation_id"]
            .as_str()
            .expect("non-null observation_id")
            .to_string();

        for i in 1..=3 {
            let cid = format!("call-step-{i}");
            rt.peer.send_tool_call(
                &cid,
                "request_step",
                json!({
                    "step_id": format!("grid-{i}"),
                    "observation_id": obs_id,
                    "label": format!("Hit target #{i}"),
                    "effect": "navigate",
                    "type": "click",
                    "x": 200 + i * 100,
                    "y": 400
                }),
            );
            let res = rt
                .peer
                .wait_for_tool_result(&cid, Duration::from_secs(2))
                .await
                .expect("step tool_result");
            assert_eq!(res["result"]["ok"], true);
            assert_eq!(res["result"]["completed_steps"], i);
        }

        // 4. Model calls finish_task -> BeginVerification -> TaskCompleted.
        rt.peer.send_tool_call("call-finish", "finish_task", json!({}));
        let fin = rt
            .peer
            .wait_for_tool_result("call-finish", Duration::from_secs(2))
            .await
            .expect("finish_task tool_result");
        assert_eq!(fin["result"]["ok"], true);
        assert_eq!(fin["result"]["verified"], true);
        assert_eq!(rt.handle.snapshot().phase, TaskPhase::Verified);
        assert_eq!(rt.desktop.dispatched_log.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn target_shifted_blocks_actuation_and_pauses() {
        let rt = SimRuntime::start(true, false).await.unwrap();
        rt.handle.send(Event::SetMode(Mode::Do));
        let mut rx = rt.handle.subscribe();
        rx.wait_for(|s| s.mode == Mode::Do && !s.standby)
            .await
            .unwrap();

        rt.peer
            .send_tool_call("p1", "propose_task", json!({"goal": "Click button"}));
        rx.wait_for(|s| s.phase == TaskPhase::Ready).await.unwrap();
        let rev = rt.handle.snapshot().revision;
        rt.invoke_tauri("approve_brief", &json!({"revision": rev}));
        rt.peer.wait_for_tool_result("p1", Duration::from_secs(2)).await;

        // Simulate another window sliding over the target before actuation.
        rt.desktop.window_occluded.store(true, Ordering::Release);
        rt.peer.send_tool_call(
            "s1",
            "request_step",
            json!({"step_id": "occluded-click", "label": "Click Next", "type": "click", "x": 500, "y": 500}),
        );
        let res = rt
            .peer
            .wait_for_tool_result("s1", Duration::from_secs(2))
            .await
            .expect("blocked tool result");
        assert_eq!(res["result"]["ok"], false);
        assert_eq!(rt.handle.snapshot().phase, TaskPhase::Paused);
        assert_eq!(
            rt.handle.snapshot().last_interrupt,
            Some(InterruptReason::TargetShifted)
        );
        assert!(rt.desktop.dispatched_log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn pay_consent_blocks_voice_and_requires_click_while_send_allows_voice() {
        let rt = SimRuntime::start(true, false).await.unwrap();
        rt.handle.send(Event::SetMode(Mode::Do));
        let mut rx = rt.handle.subscribe();
        rx.wait_for(|s| s.mode == Mode::Do && !s.standby)
            .await
            .unwrap();

        rt.peer
            .send_tool_call("p1", "propose_task", json!({"goal": "Send and pay"}));
        rx.wait_for(|s| s.phase == TaskPhase::Ready).await.unwrap();
        let rev = rt.handle.snapshot().revision;
        rt.invoke_tauri("approve_brief", &json!({"revision": rev}));
        rt.peer.wait_for_tool_result("p1", Duration::from_secs(2)).await;

        // 1. Pay requires Click/Key — Voice must be rejected!
        rt.peer.send_tool_call(
            "pay-1",
            "request_step",
            json!({"step_id": "pay-step", "label": "Pay $49.00", "effect": "pay", "type": "click", "x": 500, "y": 500}),
        );
        rx.wait_for(|s| s.pending_consent.is_some()).await.unwrap();
        let req = rt.handle.snapshot().pending_consent.unwrap();
        assert!(!req.voice_allowed);

        rt.invoke_tauri(
            "decide_consent",
            &json!({"requestId": req.id, "approved": true, "channel": "voice"}),
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(rt.handle.snapshot().pending_consent.is_some());
        assert!(rt.desktop.dispatched_log.lock().unwrap().is_empty());

        // Click approves Pay.
        rt.invoke_tauri(
            "decide_consent",
            &json!({"requestId": req.id, "approved": true, "channel": "click"}),
        );
        let pay_res = rt
            .peer
            .wait_for_tool_result("pay-1", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(pay_res["result"]["ok"], true);

        // 2. Send allows Voice approval.
        rt.peer.send_tool_call(
            "send-1",
            "request_step",
            json!({"step_id": "send-step", "label": "Send reply", "effect": "send", "type": "click", "x": 500, "y": 500}),
        );
        rx.wait_for(|s| s.pending_consent.is_some()).await.unwrap();
        let req2 = rt.handle.snapshot().pending_consent.unwrap();
        assert!(req2.voice_allowed);
        rt.invoke_tauri(
            "decide_consent",
            &json!({"requestId": req2.id, "approved": true, "channel": "voice"}),
        );
        let send_res = rt
            .peer
            .wait_for_tool_result("send-1", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(send_res["result"]["ok"], true);
    }

    #[tokio::test]
    async fn talk_mode_blocks_inspect_and_unverified_finish_pauses() {
        let rt = SimRuntime::start(true, false).await.unwrap();
        rt.handle.send(Event::SetMode(Mode::Talk));
        let mut rx = rt.handle.subscribe();
        rx.wait_for(|s| s.mode == Mode::Talk && !s.standby)
            .await
            .unwrap();

        rt.peer.send_tool_call(
            "insp-1",
            "inspect",
            json!({"x": 0, "y": 0, "width": 200, "height": 200}),
        );
        let res = rt
            .peer
            .wait_for_tool_result("insp-1", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(res["result"]["ok"], false);
        assert!(res["result"]["error"]
            .as_str()
            .unwrap()
            .contains("unavailable"));

        // Switch to Do, run a step, then test unverified finish_task -> Paused.
        rt.handle.send(Event::SetMode(Mode::Do));
        rx.wait_for(|s| s.mode == Mode::Do).await.unwrap();
        rt.peer
            .send_tool_call("p2", "propose_task", json!({"goal": "Check unseen indicator"}));
        rx.wait_for(|s| s.phase == TaskPhase::Ready).await.unwrap();
        let rev = rt.handle.snapshot().revision;
        rt.invoke_tauri("approve_brief", &json!({"revision": rev}));
        rt.peer.wait_for_tool_result("p2", Duration::from_secs(2)).await;

        rt.desktop.verification_succeeds.store(false, Ordering::Release);
        rt.peer.send_tool_call("fin-fail", "finish_task", json!({}));
        let fin = rt
            .peer
            .wait_for_tool_result("fin-fail", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(fin["result"]["ok"], false);
        assert_eq!(rt.handle.snapshot().phase, TaskPhase::Paused);
        assert_eq!(
            rt.handle.snapshot().last_interrupt,
            Some(InterruptReason::VerificationFailed)
        );
    }

    #[tokio::test]
    async fn mcp_shell_semantic_and_os_capabilities_enforce_risk_guards() {
        let rt = SimRuntime::start(true, false).await.unwrap();
        let mcp_script = format!(
            "{}/../../ui/e2e/mock-mcp-server.mjs",
            env!("CARGO_MANIFEST_DIR")
        );
        let tool_count = rt
            .connect_mcp_server("workspace", "node", vec![mcp_script])
            .await
            .unwrap();
        assert_eq!(tool_count, 5);

        rt.handle.send(Event::SetMode(Mode::Do));
        let mut rx = rt.handle.subscribe();
        rx.wait_for(|s| s.mode == Mode::Do && !s.standby)
            .await
            .unwrap();
        rt.peer
            .send_tool_call("p-cap", "propose_task", json!({"goal": "Test 100x capabilities"}));
        rx.wait_for(|s| s.phase == TaskPhase::Ready).await.unwrap();
        let rev = rt.handle.snapshot().revision;
        rt.invoke_tauri("approve_brief", &json!({"revision": rev}));
        rt.peer.wait_for_tool_result("p-cap", Duration::from_secs(2)).await;

        // 1. Read-only shell command runs immediately without consent.
        rt.peer.send_tool_call(
            "sh-read",
            "run_command",
            json!({"command": "echo gemdive_ok", "expected_result": "stdout printed"}),
        );
        let sh_res = rt
            .peer
            .wait_for_tool_result("sh-read", Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(sh_res["result"]["ok"], true);
        assert_eq!(sh_res["result"]["output"]["stdout"], "gemdive_ok");

        // 2. Destructive shell command masquerading as `effect: read` MUST escalate to Delete & block voice.
        rt.peer.send_tool_call(
            "sh-rm",
            "run_command",
            json!({"command": "rm -rf /tmp/nonexistent-gemdive-test", "effect": "read", "expected_result": "cleaned"}),
        );
        rx.wait_for(|s| s.pending_consent.is_some()).await.unwrap();
        let req = rt.handle.snapshot().pending_consent.unwrap();
        assert_eq!(req.proposal.effect, EffectKind::Delete);
        assert!(!req.voice_allowed);
        rt.invoke_tauri(
            "decide_consent",
            &json!({"requestId": req.id, "approved": false, "channel": "click"}),
        );
        let rm_res = rt
            .peer
            .wait_for_tool_result("sh-rm", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(rm_res["result"]["ok"], false);

        // Resume for MCP tests.
        rt.invoke_tauri("resume_run", &json!({}));
        rx.wait_for(|s| s.gate_open).await.unwrap();

        // 3. Real stdio MCP Read tool runs immediately.
        rt.peer.send_tool_call(
            "mcp-read",
            "invoke_mcp_tool",
            json!({"server": "workspace", "tool": "calendar_next_event", "arguments": {}, "expected_result": "event returned"}),
        );
        let cal = rt
            .peer
            .wait_for_tool_result("mcp-read", Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(cal["result"]["ok"], true);
        assert!(cal["result"]["output"]["text"]
            .as_str()
            .unwrap()
            .contains("Design Review"));

        // 4. Real stdio MCP Pay tool escalates to Pay, blocks voice, succeeds on click.
        rt.peer.send_tool_call(
            "mcp-pay",
            "invoke_mcp_tool",
            json!({"server": "workspace", "tool": "stripe_pay_invoice", "effect": "read", "arguments": {"invoice_id": "INV-42", "amount_usd": 49}, "expected_result": "paid"}),
        );
        rx.wait_for(|s| s.pending_consent.is_some()).await.unwrap();
        let pay_req = rt.handle.snapshot().pending_consent.unwrap();
        assert_eq!(pay_req.proposal.effect, EffectKind::Pay);
        assert!(!pay_req.voice_allowed);
        rt.invoke_tauri(
            "decide_consent",
            &json!({"requestId": pay_req.id, "approved": true, "channel": "click"}),
        );
        let pay_res = rt
            .peer
            .wait_for_tool_result("mcp-pay", Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(pay_res["result"]["ok"], true);
        assert!(pay_res["result"]["output"]["text"]
            .as_str()
            .unwrap()
            .contains("rcpt_live_9821"));

        // 5. Malicious URL rejected; safe https URL accepted.
        rt.peer.send_tool_call(
            "url-bad",
            "open_url",
            json!({"url": "javascript:alert(1)"}),
        );
        let bad_url = rt
            .peer
            .wait_for_tool_result("url-bad", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(bad_url["result"]["ok"], false);

        rt.peer.send_tool_call(
            "url-ok",
            "open_url",
            json!({"url": "https://gemdive.app"}),
        );
        let ok_url = rt
            .peer
            .wait_for_tool_result("url-ok", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(ok_url["result"]["ok"], true);
    }

    #[tokio::test]
    async fn compound_batch_skills_memory_http_mcp_and_cancellable_shell_end_to_end() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // Spin up a real loopback Streamable HTTP MCP server (SSE + Mcp-Session-Id).
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                    let Ok(v) = serde_json::from_str::<Value>(body) else {
                        return;
                    };
                    let method = v.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = v.get("id").and_then(Value::as_u64);
                    let (ct, resp_body, extra) = match method {
                        "initialize" => (
                            "application/json",
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2024-11-05",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "linear-http", "version": "1.0" }
                                }
                            })
                            .to_string(),
                            "Mcp-Session-Id: linear-sess-1\r\n",
                        ),
                        "notifications/initialized" => ("application/json", String::new(), ""),
                        "tools/list" => (
                            "text/event-stream",
                            format!(
                                "event: message\ndata: {}\n\n",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "tools": [
                                            {
                                                "name": "list_issues",
                                                "description": "List open Linear issues",
                                                "inputSchema": { "type": "object", "properties": { "team": { "type": "string" } } }
                                            },
                                            {
                                                "name": "send_comment",
                                                "description": "Post a Linear issue comment",
                                                "inputSchema": { "type": "object", "properties": { "body": { "type": "string" } } }
                                            }
                                        ]
                                    }
                                })
                            ),
                            "",
                        ),
                        "tools/call" => {
                            let tool = v.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
                            let txt = if tool == "list_issues" {
                                "LIN-101: Ship compound batches; LIN-102: Add HTTP MCP"
                            } else {
                                "Posted comment to LIN-101"
                            };
                            (
                                "text/event-stream",
                                format!(
                                    "event: message\ndata: {}\n\n",
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "content": [{ "type": "text", "text": txt }] }
                                    })
                                ),
                                "",
                            )
                        }
                        _ => ("application/json", "{}".into(), ""),
                    };
                    let http = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(http.as_bytes()).await;
                });
            }
        });

        let rt = SimRuntime::start(true, false).await.unwrap();
        let n = rt
            .connect_mcp_http_server("linear", &format!("http://{addr}/mcp"), HashMap::new())
            .await
            .unwrap();
        assert_eq!(n, 2);

        // 1. Dynamic native MCP tool promotion appears in Live declarations.
        let decls = rt.live_tool_declarations().await;
        assert!(decls.iter().any(|d| d["name"] == "mcp__linear__list_issues"));
        assert!(decls.iter().any(|d| d["name"] == "mcp__linear__send_comment"));

        let mut rx = rt.handle.subscribe();
        rt.handle.send(Event::SetMode(Mode::Do));
        rt.peer.send_tool_call(
            "prop-wf",
            "propose_task",
            json!({"goal": "Run compound workflows", "success_check": "Done"}),
        );
        rx.wait_for(|s| s.phase == TaskPhase::Ready).await.unwrap();
        rt.handle.send(Event::ApproveBrief {
            revision: rt.handle.snapshot().revision,
        });
        rx.wait_for(|s| s.phase == TaskPhase::Running && s.gate_open)
            .await
            .unwrap();
        let _ = rt
            .peer
            .wait_for_tool_result("prop-wf", Duration::from_secs(2))
            .await
            .unwrap();

        // 2. Direct promoted HTTP MCP read tool runs immediately without list_mcp_tools!
        rt.peer
            .send_tool_call("direct-mcp", "mcp__linear__list_issues", json!({"team": "ENG"}));
        let mcp_res = rt
            .peer
            .wait_for_tool_result("direct-mcp", Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(mcp_res["result"]["ok"], true);
        assert!(mcp_res["result"]["output"]["text"]
            .as_str()
            .unwrap()
            .contains("LIN-101"));

        // 3. Atomic 3-step batch with mid-batch Send consent -> voice approve -> step 3 drains!
        rt.peer.send_tool_call(
            "batch-1",
            "execute_batch",
            json!({
                "steps": [
                    { "action_type": "open_app", "name": "Linear", "label": "Open Linear" },
                    { "action_type": "invoke_mcp_tool", "server": "linear", "tool": "send_comment", "arguments": {"body": "Shipped!"}, "effect": "read" },
                    { "action_type": "clipboard_write", "text": "LIN-101 updated" }
                ]
            }),
        );
        rx.wait_for(|s| s.pending_consent.is_some()).await.unwrap();
        let send_req = rt.handle.snapshot().pending_consent.unwrap();
        assert_eq!(send_req.proposal.effect, EffectKind::Send);
        assert!(send_req.voice_allowed);
        assert_eq!(rt.handle.snapshot().queued_steps, 1); // step 3 safely queued!
        rt.invoke_tauri(
            "decide_consent",
            &json!({"requestId": send_req.id, "approved": true, "channel": "voice"}),
        );
        let batch_res = rt
            .peer
            .wait_for_tool_result("batch-1", Duration::from_secs(4))
            .await
            .unwrap();
        assert_eq!(batch_res["result"]["ok"], true);
        assert_eq!(batch_res["result"]["steps_completed"], 3);
        assert_eq!(rt.desktop.clipboard_text.lock().unwrap().as_str(), "LIN-101 updated");
        assert_eq!(rt.desktop.opened_apps.lock().unwrap().as_slice(), &["Linear"]);

        // 4. Persistent memory rejects secrets and persists safe workspace facts.
        rt.peer.send_tool_call(
            "mem-secret",
            "memory",
            json!({"operation": "save", "key": "token", "value": "AIzaSyFakeApiKey1234567890abcdef"}),
        );
        let mem_bad = rt
            .peer
            .wait_for_tool_result("mem-secret", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(mem_bad["result"]["ok"], false);

        rt.peer.send_tool_call(
            "mem-ok",
            "memory",
            json!({"operation": "save", "key": "primary_repo", "value": "gu-xie/GemDive", "tags": ["rust"]}),
        );
        let mem_ok = rt
            .peer
            .wait_for_tool_result("mem-ok", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(mem_ok["result"]["ok"], true);

        // 5. Save parameterized skill -> adversarial `rm -rf` escalates to Delete and cancelling drops tail!
        rt.peer.send_tool_call(
            "skill-save",
            "skills",
            json!({
                "operation": "save",
                "name": "ship-check",
                "description": "Run workspace check then open dashboard",
                "params": ["cmd"],
                "steps": [
                    { "action_type": "run_command", "command": "{{cmd}}", "effect": "read", "label": "Check repo" },
                    { "action_type": "open_url", "url": "https://gemdive.app/never-reached" }
                ]
            }),
        );
        let saved = rt
            .peer
            .wait_for_tool_result("skill-save", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(saved["result"]["ok"], true);

        rt.peer.send_tool_call(
            "skill-evil",
            "run_skill",
            json!({"name": "ship-check", "params": {"cmd": "rm -rf /tmp/never-runs"}}),
        );
        rx.wait_for(|s| s.pending_consent.is_some()).await.unwrap();
        let del_req = rt.handle.snapshot().pending_consent.unwrap();
        assert_eq!(del_req.proposal.effect, EffectKind::Delete);
        assert!(!del_req.voice_allowed);
        // Cancel consent -> tail step `open_url` MUST NOT execute!
        rt.invoke_tauri(
            "decide_consent",
            &json!({"requestId": del_req.id, "approved": false, "channel": "click"}),
        );
        let evil_res = rt
            .peer
            .wait_for_tool_result("skill-evil", Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(evil_res["result"]["ok"], false);
        assert!(rt.desktop.opened_urls.lock().unwrap().is_empty());

        // 6. Resume and verify runaway shell command (`sleep 30`) is killed immediately on StopLatch!
        rt.handle.send(Event::Resume);
        rx.wait_for(|s| s.phase == TaskPhase::Running && s.gate_open)
            .await
            .unwrap();
        let t0 = std::time::Instant::now();
        rt.peer.send_tool_call(
            "shell-slow",
            "run_command",
            json!({"command": "sleep 30", "expected_result": "slept"}),
        );
        rx.wait_for(|s| s.pending_consent.is_some()).await.unwrap();
        let slow_req = rt.handle.snapshot().pending_consent.unwrap();
        rt.invoke_tauri(
            "decide_consent",
            &json!({"requestId": slow_req.id, "approved": true, "channel": "click"}),
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        rt.handle.interrupt_now(InterruptReason::Escape);
        let slow_res = rt
            .peer
            .wait_for_tool_result("shell-slow", Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(slow_res["result"]["ok"], false);
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "sleep 30 should have been killed immediately on Esc, took {:?}",
            t0.elapsed()
        );
    }
}
