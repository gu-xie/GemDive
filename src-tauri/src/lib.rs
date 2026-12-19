mod decision_bridge;
mod drag;
mod keychain;
mod live_bridge;
mod observations;
mod telemetry;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use gemdive_acp::{is_agy_installed, AcpEvent, AcpSession, AcpSessionInfo};
use gemdive_capture::{
    capture_display, crop_jpeg, display_bounds, display_containing_point, main_display_bounds,
    patch_matches, recognize_text, render_marked_copy, CaptureWorker, FrameCache, MarkedBox,
    LIVE_JPEG_QUALITY, LIVE_MAX_LONG_EDGE,
};
use gemdive_core::guard::{
    validate_batch, DEFAULT_PATCH_MAX_DIFF, POST_APPROVAL_PAUSE_MS, UNCHANGED_FRAME_RETRY_MS,
};
use gemdive_core::{
    parse_local_command, ActionKind, ApprovalChannel, CommandHandler, ConsentRequest, EffectKind,
    EngineStatus, Event, InterruptReason, LocalCommand, MemoryStore, Mode, OverlayVisualState,
    Proposal, StopLatch, TaskBrief, TaskCheckpoint, TaskController, TaskHandle, TaskPhase,
    TaskSnapshot, UsageEntry, UsageTotals,
};
use gemdive_gemini::decision::{
    rank_candidates, CandidateControl, CandidateSet, Verdict, DEFAULT_BLOCKED_THRESHOLD,
    DEFAULT_MIN_CONFIDENCE, DEFAULT_MIN_MARGIN,
};
use gemdive_gemini::hydrogen::{DesktopAction, HydrogenRequest};
use gemdive_gemini::live::LiveModel;
use gemdive_gemini::{verify_api_key as verify_gemini_key, MODEL_DECISION_2, MODEL_HYDROGEN_4};
use gemdive_input::{
    check_permissions, collect_visible_controls, current_cursor_location,
    is_screen_recording_granted, is_secure_event_input_enabled, matches_expected,
    probe_element_at, request_accessibility_prompt, request_microphone_access, InputDriver,
    MonitorEvent, TakeoverMonitor,
};
use keychain::ApiKeyStatus;
use live_bridge::{LiveRuntime, VoicePrefs};
use telemetry::{
    DiagnosticsExportResult, DiagnosticsStatus, TelemetryLog, TelemetrySnapshot,
};

static PANIC_TELEMETRY: OnceLock<Arc<TelemetryLog>> = OnceLock::new();
use tauri::image::Image;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
#[cfg(target_os = "macos")]
use tauri::window::{Effect, EffectState, EffectsBuilder};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, State, WebviewUrl,
    WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tauri_plugin_updater::UpdaterExt;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

const SNAPSHOT_EVENT: &str = "gemdive://snapshot";
const CURSOR_EVENT: &str = "gemdive://cursor";
const CAPTURE_RECT_EVENT: &str = "gemdive://capture-rect";
const SETTINGS_EVENT: &str = "gemdive://settings";
pub const TELEMETRY_EVENT: &str = "gemdive://telemetry";
const UPDATE_AVAILABLE_EVENT: &str = "gemdive://update-available";
const UPDATE_PROGRESS_EVENT: &str = "gemdive://update-progress";
const DEV_MODE: bool = cfg!(debug_assertions);

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub date: Option<String>,
    pub notes: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub done: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HotkeyMode {
    Toggle,
    Hold,
    Push,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SessionEngine {
    #[serde(rename = "duplex-1", alias = "duplex1", alias = "gemini-live-duplex-1")]
    Duplex1,
    #[serde(rename = "live-1", alias = "live1", alias = "gemini-live-1")]
    Live1,
    #[serde(rename = "decision-2", alias = "decision2", alias = "gemini-decision-2")]
    Decision2,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub hotkey_mode: HotkeyMode,
    #[serde(default = "default_hotkey_shortcut")]
    pub hotkey_shortcut: String,
    pub auto_hide_dock: bool,
    pub auto_hide_delay_ms: u64,
    #[serde(default)]
    pub allow_screenshots: bool,
    #[serde(default = "default_persist_telemetry")]
    pub persist_telemetry: bool,
    pub voice_enabled: bool,
    pub voice_volume: f32,
    pub voice_name: String,
    pub voice_language: String,
    pub thinking_level: String,
    pub greet_on_connect: bool,
    #[serde(default)]
    pub local_planner: String,
    pub system_prompt_extra: String,
    pub default_model: SessionEngine,
}

fn default_hotkey_shortcut() -> String {
    "Control+Space".into()
}

fn default_persist_telemetry() -> bool {
    true
}

fn format_shortcut_label(shortcut: &str) -> String {
    match shortcut {
        "Control+Space" => "⌃ Space".into(),
        "Alt+Space" => "⌥ Space".into(),
        "Alt+KeyG" => "⌥ G".into(),
        "Super+Shift+KeyG" => "⌘ ⇧ G".into(),
        other => other.to_string(),
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            local_planner: String::new(),
            hotkey_mode: HotkeyMode::Toggle,
            hotkey_shortcut: default_hotkey_shortcut(),
            auto_hide_dock: true,
            auto_hide_delay_ms: 4_000,
            allow_screenshots: false,
            persist_telemetry: true,
            voice_enabled: true,
            voice_volume: 1.0,
            voice_name: "Fola".into(),
            voice_language: "en-US".into(),
            thinking_level: "minimal".into(),
            greet_on_connect: true,
            system_prompt_extra: String::new(),
            default_model: SessionEngine::Live1,
        }
    }
}

impl AppSettings {
    fn load(memory: &MemoryStore) -> Self {
        let mut s = Self::default();
        if let Some(v) = memory.get_setting("hotkey_mode") {
            if v == "push" {
                s.hotkey_mode = HotkeyMode::Push;
            } else if v == "hold" {
                s.hotkey_mode = HotkeyMode::Hold;
            }
        }
        if let Some(v) = memory.get_setting("hotkey_shortcut") {
            if matches!(
                v.as_str(),
                "Control+Space" | "Alt+Space" | "Alt+KeyG" | "Super+Shift+KeyG"
            ) {
                s.hotkey_shortcut = v;
            }
        }
        if let Some(v) = memory.get_setting("auto_hide_dock") {
            s.auto_hide_dock = v != "0";
        }
        if let Some(v) = memory.get_setting("auto_hide_delay_ms") {
            if let Ok(ms) = v.parse::<u64>() {
                s.auto_hide_delay_ms = ms.clamp(1_000, 60_000);
            }
        }
        if let Some(v) = memory.get_setting("allow_screenshots") {
            s.allow_screenshots = v == "1";
        }
        if let Some(v) = memory.get_setting("persist_telemetry") {
            s.persist_telemetry = v != "0";
        }
        if let Some(v) = memory.get_setting("voice_enabled") {
            s.voice_enabled = v != "0";
        }
        if let Some(v) = memory.get_setting("voice_volume") {
            if let Ok(vol) = v.parse::<f32>() {
                s.voice_volume = vol.clamp(0.0, 1.0);
            }
        }
        if let Some(v) = memory.get_setting("voice_name") {
            if !v.trim().is_empty() {
                s.voice_name = v;
            }
        }
        if let Some(v) = memory.get_setting("voice_language") {
            if !v.trim().is_empty() {
                s.voice_language = v;
            }
        }
        if let Some(v) = memory.get_setting("thinking_level") {
            if matches!(v.as_str(), "minimal" | "low" | "medium" | "high") {
                s.thinking_level = v;
            }
        }
        if let Some(v) = memory.get_setting("greet_on_connect") {
            s.greet_on_connect = v != "0";
        }
        s.local_planner = memory.get_setting("local_planner").unwrap_or_default();
        if let Some(v) = memory.get_setting("system_prompt_extra") {
            s.system_prompt_extra = v;
        }
        if let Some(v) = memory.get_setting("default_model") {
            if let Ok(m) = serde_json::from_str::<SessionEngine>(&format!("\"{v}\"")) {
                s.default_model = m;
            }
        }
        s
    }

    fn save(&self, memory: &MemoryStore) {
        let _ = memory.set_setting(
            "hotkey_mode",
            match self.hotkey_mode {
                HotkeyMode::Toggle => "toggle",
                HotkeyMode::Hold => "hold",
                HotkeyMode::Push => "push",
            },
        );
        let _ = memory.set_setting("hotkey_shortcut", &self.hotkey_shortcut);
        let _ = memory.set_setting("auto_hide_dock", if self.auto_hide_dock { "1" } else { "0" });
        let _ = memory.set_setting("auto_hide_delay_ms", &self.auto_hide_delay_ms.to_string());
        let _ = memory.set_setting(
            "allow_screenshots",
            if self.allow_screenshots { "1" } else { "0" },
        );
        let _ = memory.set_setting(
            "persist_telemetry",
            if self.persist_telemetry { "1" } else { "0" },
        );
        let _ = memory.set_setting("voice_enabled", if self.voice_enabled { "1" } else { "0" });
        let _ = memory.set_setting("voice_volume", &format!("{:.2}", self.voice_volume));
        let _ = memory.set_setting("voice_name", self.voice_name.trim());
        let _ = memory.set_setting("voice_language", self.voice_language.trim());
        let _ = memory.set_setting("thinking_level", self.thinking_level.trim());
        let _ = memory.set_setting(
            "greet_on_connect",
            if self.greet_on_connect { "1" } else { "0" },
        );
        let _ = memory.set_setting("local_planner", self.local_planner.trim());
        let _ = memory.set_setting("system_prompt_extra", &self.system_prompt_extra);
        let _ = memory.set_setting(
            "default_model",
            match self.default_model {
                SessionEngine::Duplex1 => "duplex-1",
                SessionEngine::Live1 => "live-1",
                SessionEngine::Decision2 => "decision-2",
            },
        );
    }

    fn to_voice_prefs(&self) -> VoicePrefs {
        VoicePrefs {
            voice: self.voice_name.clone(),
            language: self.voice_language.clone(),
            thinking_level: self.thinking_level.clone(),
            system_prompt_extra: self.system_prompt_extra.clone(),
            greet_on_connect: self.greet_on_connect,
        }
    }
}

fn record_telemetry(
    app: &AppHandle,
    telemetry: &TelemetryLog,
    category: &str,
    label: impl Into<String>,
    duration_ms: Option<u64>,
    ok: bool,
    detail: Option<String>,
) {
    telemetry.record(category, label, duration_ms, ok, detail);
    let _ = app.emit(TELEMETRY_EVENT, &telemetry.snapshot());
}

fn sync_dock_and_overlay_visibility(
    app: &AppHandle,
    snap: &TaskSnapshot,
    settings: &AppSettings,
    hide_gen: &Arc<AtomicU64>,
    dock_pinned: &Arc<AtomicBool>,
) {
    if let Some(overlay) = app.get_webview_window("overlay") {
        // Mirrors the capture condition in live_bridge: frames go to Gemini only then.
        let sharing_screen = !snap.standby
            && snap.live_connected
            && matches!(snap.mode, Mode::Watch | Mode::Do)
            && snap.permissions.screen_recording;
        let show_overlay = !snap.standby
            && (sharing_screen
                || snap.overlay.cursor_visible
                || snap.overlay.pill.is_some()
                || snap.overlay.target_ring.is_some()
                || snap.overlay.typing_caret.is_some());
        if overlay.is_visible().ok() != Some(show_overlay) {
            let app_clone = app.clone();
            let _ = app.run_on_main_thread(move || {
                if let Some(ov) = app_clone.get_webview_window("overlay") {
                    if show_overlay {
                        show_floating_window(&ov, FloatingTier::Overlay);
                    } else {
                        let _ = ov.hide();
                    }
                }
            });
        }
    }

    let keep_dock = !snap.standby
        || snap.live_connecting
        || snap.live_connected
        || snap.pending_consent.is_some()
        || snap.active_brief.is_some()
        || dock_pinned.load(Ordering::Acquire)
        || matches!(
            snap.phase,
            TaskPhase::Running
                | TaskPhase::Ready
                | TaskPhase::Paused
                | TaskPhase::Draft
                | TaskPhase::Clarify
        );

    if keep_dock || !settings.auto_hide_dock {
        hide_gen.fetch_add(1, Ordering::AcqRel);
        if let Some(dock) = app.get_webview_window("dock") {
            if !dock.is_visible().unwrap_or(false) {
                let app_clone = app.clone();
                let _ = app.run_on_main_thread(move || {
                    if let Some(d) = app_clone.get_webview_window("dock") {
                        show_floating_window(&d, FloatingTier::Dock);
                    }
                });
            }
        }
        return;
    }

    let my_gen = hide_gen.fetch_add(1, Ordering::AcqRel) + 1;
    let delay = Duration::from_millis(settings.auto_hide_delay_ms.clamp(1_000, 60_000));
    let app_clone = app.clone();
    let gen_clone = Arc::clone(hide_gen);
    let pinned_clone = Arc::clone(dock_pinned);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(delay).await;
        if gen_clone.load(Ordering::Acquire) == my_gen && !pinned_clone.load(Ordering::Acquire) {
            if let Some(dock) = app_clone.get_webview_window("dock") {
                let _ = dock.hide();
            }
        }
    });
}

#[derive(Default)]
struct AcpUiState {
    running: bool,
    status_text: Option<String>,
}

struct AppState {
    working: Mutex<observations::WorkingSet>,
    handle: TaskHandle,
    driver: InputDriver,
    live: LiveRuntime,
    memory: MemoryStore,
    telemetry: Arc<TelemetryLog>,
    settings: Arc<Mutex<AppSettings>>,
    hold_mode: Arc<AtomicBool>,
    hotkey_status: Arc<Mutex<String>>,
    hide_dock_gen: Arc<AtomicU64>,
    dock_pinned: Arc<AtomicBool>,
    pending_update: Arc<Mutex<Option<UpdateInfo>>>,
    monitor: Mutex<Option<TakeoverMonitor>>,
    _capture_worker: CaptureWorker,
    acp: Arc<tokio::sync::Mutex<Option<AcpSession>>>,
    acp_ui: Arc<Mutex<AcpUiState>>,
    acp_available: bool,
    last_approved_ms: Arc<AtomicU64>,
    overlay_origin: Arc<Mutex<(f64, f64)>>,
    overlay_bounds: Arc<Mutex<gemdive_core::Rect>>,
    mcp: gemdive_mcp::McpHub,
    step_outputs: Arc<Mutex<std::collections::HashMap<String, serde_json::Value>>>,
    ui_elements: Arc<Mutex<Vec<gemdive_input::AxControl>>>,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CursorUpdate {
    x: f64,
    y: f64,
    gliding: bool,
    following: bool,
    origin_x: f64,
    origin_y: f64,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CaptureRectUpdate {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    origin_x: f64,
    origin_y: f64,
}

struct ShellHandler {
    app: AppHandle,
    driver: InputDriver,
    live: LiveRuntime,
    last_approved_ms: Arc<AtomicU64>,
    was_gate_open: AtomicBool,
    was_review_ready: AtomicBool,
    was_do_mode: AtomicBool,
}

// Event taps must never wait for a main-thread window query.
static DOCK_FOCUSED: AtomicBool = AtomicBool::new(false);

const CAPABILITY_CMD_TIMEOUT: Duration = Duration::from_secs(20);

/// Terminates the entire Unix process group spawned for a shell command so
/// grandchildren (pipelines, `sleep`, child scripts) never survive `Esc`/timeout.
fn kill_process_group(pid: Option<u32>) {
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
}

/// Executes one non-pointer capability action (`OpenUrl`, `OpenApp`,
/// `ClipboardWrite`, `RunCommand`, `InvokeTool`) after reducer + guard approval,
/// honoring `CancellationToken` (`StopLatch` / `Esc`) and strict execution timeouts.
async fn execute_capability_action(
    app: &AppHandle,
    action: &ActionKind,
    mcp: &gemdive_mcp::McpHub,
    token: &CancellationToken,
) -> Result<serde_json::Value, String> {
    if token.is_cancelled() {
        return Err("cancelled".into());
    }
    match action {
        ActionKind::OpenUrl { url } => {
            #[cfg(target_os = "macos")]
            let status = tokio::process::Command::new("/usr/bin/open")
                .arg(url)
                .status()
                .await
                .map_err(|e| format!("failed to open URL: {e}"))?;
            #[cfg(not(target_os = "macos"))]
            let status = tokio::process::Command::new("xdg-open")
                .arg(url)
                .status()
                .await
                .map_err(|e| format!("failed to open URL: {e}"))?;
            if status.success() {
                Ok(serde_json::json!({ "opened_url": url }))
            } else {
                Err(format!("open URL exited with {status}"))
            }
        }
        ActionKind::OpenApp { name } => {
            let name_owned = name.clone();
            let opened = tokio::select! {
                biased;
                _ = token.cancelled() => return Err("cancelled".into()),
                res = tokio::task::spawn_blocking(move || launch_app(&name_owned)) => {
                    res.map_err(|e| e.to_string())??
                }
            };
            let app_bg = app.clone();
            let opened_bg = opened.clone();
            let _ = tokio::select! {
                biased;
                _ = token.cancelled() => return Err("cancelled".into()),
                r = tokio::task::spawn_blocking(move || {
                    let _ = follow_app_display(&app_bg, &opened_bg, 6, 60);
                }) => r,
            };
            Ok(serde_json::json!({ "opened_app": opened }))
        }
        ActionKind::ClipboardWrite { text } => {
            use tokio::io::AsyncWriteExt;
            #[cfg(target_os = "macos")]
            let mut child = tokio::process::Command::new("/usr/bin/pbcopy")
                .stdin(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| format!("pbcopy failed: {e}"))?;
            #[cfg(not(target_os = "macos"))]
            let mut child = tokio::process::Command::new("xclip")
                .args(["-selection", "clipboard"])
                .stdin(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| format!("clipboard failed: {e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => return Err("cancelled".into()),
                    res = stdin.write_all(text.as_bytes()) => {
                        res.map_err(|e| format!("clipboard write failed: {e}"))?;
                    }
                }
            }
            let status = tokio::select! {
                biased;
                _ = token.cancelled() => return Err("cancelled".into()),
                st = child.wait() => st.map_err(|e| format!("clipboard wait failed: {e}"))?,
            };
            if status.success() {
                Ok(serde_json::json!({ "copied_bytes": text.len() }))
            } else {
                Err(format!("clipboard write exited with {status}"))
            }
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
            let child = cmd
                .spawn()
                .map_err(|e| format!("command execution failed: {e}"))?;
            let pgid = child.id();
            let out = tokio::select! {
                biased;
                _ = token.cancelled() => {
                    kill_process_group(pgid);
                    return Err("command cancelled".into());
                }
                res = tokio::time::timeout(CAPABILITY_CMD_TIMEOUT, child.wait_with_output()) => {
                    match res {
                        Ok(Ok(o)) => o,
                        Ok(Err(e)) => {
                            kill_process_group(pgid);
                            return Err(format!("command execution failed: {e}"));
                        }
                        Err(_) => {
                            kill_process_group(pgid);
                            return Err(format!("command timed out after {}s", CAPABILITY_CMD_TIMEOUT.as_secs()));
                        }
                    }
                }
            };
            let truncate = |bytes: &[u8]| {
                let s = String::from_utf8_lossy(bytes);
                if s.chars().count() > 4096 {
                    format!("{}… [truncated]", s.chars().take(4096).collect::<String>())
                } else {
                    s.into_owned()
                }
            };
            let stdout = truncate(&out.stdout);
            let stderr = truncate(&out.stderr);
            let code = out.status.code().unwrap_or(-1);
            if out.status.success() {
                Ok(serde_json::json!({
                    "exit_code": code,
                    "stdout": stdout,
                    "stderr": stderr,
                }))
            } else {
                Err(format!("command exited {code}: {stderr}"))
            }
        }
        ActionKind::InvokeTool {
            server,
            tool,
            arguments,
        } => {
            let res = tokio::select! {
                biased;
                _ = token.cancelled() => return Err("MCP tool call cancelled".into()),
                r = mcp.call_tool(server, tool, arguments.clone()) => r.map_err(|e| e.to_string())?,
            };
            if res.is_error {
                Err(res.text)
            } else {
                Ok(serde_json::json!({
                    "server": server,
                    "tool": tool,
                    "text": res.text,
                    "result": res.raw,
                }))
            }
        }
        _ => Err("not a capability action".into()),
    }
}

/// Returns `true` when an action should capture a synchronous post-action frame
/// before returning `ActionVerified`. Fast routine gestures (`Move`, `Wait`,
/// `KeyChord`, `Scroll`, `TypeText`) return immediately and refresh the frame
/// asynchronously so rapid inputs (e.g. arrow keys or scrolling) feel instant
/// and never falsely pause when a screen edge or blocked tile doesn't move.
fn needs_sync_post_capture(proposal: &Proposal) -> bool {
    proposal.effect.requires_consent()
        || proposal.target.is_some()
        || matches!(
            proposal.action,
            ActionKind::Click { .. } | ActionKind::DoubleClick { .. }
        )
}

/// Only consent-gated actions or explicit `target` patches require a blocking
/// pre-action capture and strict verification check.
fn needs_strict_verification(proposal: &Proposal) -> bool {
    proposal.effect.requires_consent() || proposal.target.is_some()
}

/// Routine non-consent actions fail cleanly via `Event::ActionFailed` so the
/// task stays `Running` (no spurious pause during Chrome navigation or dynamic
/// UI transitions). Sensitive consent-gated actions always fail closed and pause.
fn fail_or_pause_step(
    handle: &TaskHandle,
    proposal: &Proposal,
    reason: InterruptReason,
    message: impl Into<String>,
) {
    if proposal.effect.requires_consent() {
        handle.interrupt_now(reason);
    } else {
        handle.send(Event::ActionFailed {
            epoch: proposal.epoch,
            step_id: proposal.step_id.clone(),
            reason: message.into(),
        });
    }
}

impl CommandHandler for ShellHandler {
    fn on_release_held_input(&self) {
        self.driver.release_held();
    }

    fn on_dispatch(&self, proposal: Proposal, token: CancellationToken) {
        let app = self.app.clone();
        // Run async non-pointer OS / shell / MCP capabilities directly on the
        // Tokio async runtime (never occupying a blocking-pool thread).
        if matches!(
            proposal.action,
            ActionKind::OpenUrl { .. }
                | ActionKind::OpenApp { .. }
                | ActionKind::ClipboardWrite { .. }
                | ActionKind::RunCommand { .. }
                | ActionKind::InvokeTool { .. }
        ) {
            tauri::async_runtime::spawn(async move {
                let epoch = proposal.epoch;
                let step_id = proposal.step_id.clone();
                let handle = app.state::<AppState>().handle.clone();
                let stale = || token.is_cancelled() || !handle.latch().allows(epoch);
                if stale() {
                    return;
                }
                if let Err(err) =
                    validate_batch(std::slice::from_ref(&proposal), epoch, proposal.revision)
                {
                    warn!(%err, "proposal rejected by guard validator");
                    fail_or_pause_step(
                        &handle,
                        &proposal,
                        InterruptReason::VerificationFailed,
                        format!("Action rejected by guard: {err}"),
                    );
                    return;
                }
                let state = app.state::<AppState>();
                let mcp = state.mcp.clone();
                let outputs = Arc::clone(&state.step_outputs);
                let cap_res =
                    execute_capability_action(&app, &proposal.action, &mcp, &token).await;
                if stale() {
                    return;
                }
                handle.send(Event::ActionDispatched {
                    epoch,
                    step_id: step_id.clone(),
                });
                match cap_res {
                    Ok(payload) => {
                        if let Ok(mut map) = outputs.lock() {
                            if map.len() > 64 {
                                map.clear();
                            }
                            map.insert(step_id.clone(), payload);
                        }
                        handle.send(Event::ActionVerified {
                            epoch,
                            step_id,
                            summary: proposal.expected_result.clone(),
                            now_ms: now_ms(),
                        });
                    }
                    Err(err) => {
                        warn!(%step_id, %err, "capability action failed");
                        if let Ok(mut map) = outputs.lock() {
                            map.insert(step_id.clone(), serde_json::json!({ "error": err }));
                        }
                        if !stale() {
                            fail_or_pause_step(
                                &handle,
                                &proposal,
                                InterruptReason::VerificationFailed,
                                err,
                            );
                        }
                    }
                }
            });
            return;
        }

        let driver = self.driver.clone();
        let frames = self.live.frames();
        let active_display_id = self.live.active_display_id();
        let last_approved = Arc::clone(&self.last_approved_ms);
        let pinned = app
            .state::<AppState>()
            .working
            .lock()
            .unwrap()
            .get(&proposal.observation_id);
        tauri::async_runtime::spawn_blocking(move || {
            let t_disp = std::time::Instant::now();
            let epoch = proposal.epoch;
            let step_id = proposal.step_id.clone();
            let handle = app.state::<AppState>().handle.clone();
            let stale = || token.is_cancelled() || !handle.latch().allows(epoch);
            if stale() {
                return;
            }

            if let Err(err) = validate_batch(std::slice::from_ref(&proposal), epoch, proposal.revision) {
                warn!(%err, "proposal rejected by guard validator");
                fail_or_pause_step(
                    &handle,
                    &proposal,
                    InterruptReason::VerificationFailed,
                    format!("Action rejected by guard: {err}"),
                );
                return;
            }

            // Never type into macOS Secure Event Input (password fields / sign-in).
            if matches!(proposal.action, ActionKind::TypeText { .. })
                && is_secure_event_input_enabled()
            {
                warn!(%step_id, "secure event input active; pausing before typing");
                app.state::<AppState>()
                    .handle
                    .interrupt_now(InterruptReason::FocusLost);
                return;
            }

            // Enforce 85 ms post-approval settle pause before re-checking pixels.
            if proposal.effect.requires_consent() {
                let approved_at = last_approved.load(Ordering::Acquire);
                let elapsed = now_ms().saturating_sub(approved_at);
                if elapsed < POST_APPROVAL_PAUSE_MS {
                    std::thread::sleep(std::time::Duration::from_millis(
                        POST_APPROVAL_PAUSE_MS - elapsed,
                    ));
                }
            }

            if stale() {
                return;
            }

            let active_display = match active_display_id.load(Ordering::Acquire) {
                0 => None,
                id => Some(id),
            };
            if proposal.observation_id.starts_with("h-obs-")
                || proposal.observation_id.starts_with("shared-")
                || proposal.observation_id.starts_with("goal-")
                || proposal.observation_id.starts_with("audio-")
            {
                let Some(seen) = pinned.as_ref() else {
                    fail_or_pause_step(
                        &handle,
                        &proposal,
                        InterruptReason::TargetShifted,
                        "Observation expired before action ran; retry with the latest screenshot",
                    );
                    return;
                };
                if is_secure_event_input_enabled() {
                    handle.interrupt_now(InterruptReason::FocusLost);
                    return;
                }
                if !is_screen_recording_granted() {
                    handle.interrupt_now(InterruptReason::PermissionLost);
                    return;
                }
                if active_display.is_some_and(|id| id != seen.frame.meta.display_id) {
                    fail_or_pause_step(
                        &handle,
                        &proposal,
                        InterruptReason::TargetShifted,
                        "Active display changed before action ran; retry on the active display",
                    );
                    return;
                }
            }
            let sync_post = needs_sync_post_capture(&proposal);
            let strict_verify = needs_strict_verification(&proposal);
            let mut before_hash = None;
            if strict_verify {
                if stale() {
                    return;
                }
                if is_secure_event_input_enabled() {
                    handle.interrupt_now(InterruptReason::FocusLost);
                    return;
                }
                if !is_screen_recording_granted() {
                    handle.interrupt_now(InterruptReason::PermissionLost);
                    return;
                }
                let ts = now_ms();
                let cached = if proposal.effect.requires_consent() {
                    None
                } else {
                    frames
                        .lock()
                        .ok()
                        .and_then(|c| c.get_fresh_for(ts, active_display))
                };
                let (fresh, was_cached) = match cached {
                    Some(f) => (f, true),
                    None => match capture_display(active_display, format!("pre-{step_id}"), ts) {
                        Ok(f) => (Arc::new(f), false),
                        Err(err) => {
                            if !stale() {
                                fail_or_pause_step(
                                    &handle,
                                    &proposal,
                                    InterruptReason::VerificationFailed,
                                    format!("Screen capture failed before action: {err}"),
                                );
                            }
                            return;
                        }
                    },
                };
                if let Some(target) = proposal.target.filter(|_| pinned.is_none()) {
                    let prev = frames
                        .lock()
                        .ok()
                        .and_then(|c| c.latest_for(Some(fresh.meta.display_id)));
                    let scaled = gemdive_core::Rect {
                        x: (target.x - fresh.meta.crop.x) * fresh.meta.scale,
                        y: (target.y - fresh.meta.crop.y) * fresh.meta.scale,
                        width: target.width * fresh.meta.scale,
                        height: target.height * fresh.meta.scale,
                    };
                    if let Some(prev_frame) = prev {
                        if !patch_matches(&prev_frame, &fresh, scaled, DEFAULT_PATCH_MAX_DIFF) {
                            if !stale() {
                                fail_or_pause_step(
                                    &handle,
                                    &proposal,
                                    InterruptReason::TargetShifted,
                                    "Target region changed before action ran; retry with the latest screenshot",
                                );
                            }
                            return;
                        }
                    }
                }
                before_hash = Some(fresh.content_hash());
                if !was_cached {
                    if let Ok(mut cache) = frames.lock() {
                        cache.push((*fresh).clone());
                    }
                }
            }
            if let Some(target) = proposal.target {
                if let Some(ax) = probe_element_at(target.center()) {
                    if !matches_expected(&ax, &proposal.label) {
                        warn!(%step_id, ?ax, label = %proposal.label, "AX identity mismatch; blocking");
                        fail_or_pause_step(
                            &handle,
                            &proposal,
                            InterruptReason::TargetShifted,
                            format!(
                                "Control under target no longer matches '{}'; retry with updated screen",
                                proposal.label
                            ),
                        );
                        return;
                    }
                }
            }

            if stale() {
                return;
            }
            if strict_verify && !is_screen_recording_granted() {
                handle.interrupt_now(InterruptReason::PermissionLost);
                return;
            }
            // Snapshot the FrameCache version before actuating so SCStream callers
            // can await the very next composited frame (~16-33 ms) instead of
            // spawning `/usr/sbin/screencapture`.
            if let Some(seen) = pinned {
                let current = frames
                    .lock()
                    .ok()
                    .and_then(|c| c.get_fresh_for(now_ms(), active_display))
                    .filter(|f| f.meta.frame_id != seen.frame.meta.frame_id)
                    .or_else(|| {
                        capture_display(active_display, format!("verify-{step_id}"), now_ms())
                            .ok()
                            .map(Arc::new)
                    });
                let allowed = current.as_ref().is_some_and(|f| seen.permits(&proposal, f));
                if !allowed {
                    if !stale() {
                        fail_or_pause_step(
                            &handle,
                            &proposal,
                            InterruptReason::TargetShifted,
                            "Window or focus changed before action ran; retry with updated screen",
                        );
                    }
                    return;
                }
            }
            if stale() {
                return;
            }

            // Guard against accidental macOS "Click wallpaper to reveal desktop"
            // triggers, and snapshot visible normal windows so we can recover if
            // Show Desktop activates anyway.
            let click_display = match &proposal.action {
                ActionKind::Click { at } | ActionKind::DoubleClick { at } => {
                    let disp = display_containing_point(*at)
                        .map(|d| d.bounds)
                        .or_else(|| resolve_display_rect(&app, active_display));
                    if gemdive_input::is_wallpaper_click(
                        *at,
                        disp,
                        &proposal.label,
                        &proposal.expected_result,
                    ) {
                        warn!(%step_id, label = %proposal.label, "blocked click on empty desktop wallpaper");
                        let state = app.state::<AppState>();
                        record_telemetry(
                            &app,
                            &state.telemetry,
                            "desktop_safety",
                            "Blocked wallpaper click",
                            Some(t_disp.elapsed().as_millis() as u64),
                            false,
                            Some(proposal.label.clone()),
                        );
                        if !stale() {
                            fail_or_pause_step(
                                &handle,
                                &proposal,
                                InterruptReason::TargetShifted,
                                "Blocked click on empty desktop wallpaper; target a window control instead",
                            );
                        }
                        return;
                    }
                    disp.map(gemdive_input::capture_desktop_snapshot)
                }
                _ => None,
            };

            // Snapshot frame version BEFORE actuation for instantaneous single-event
            // gestures (`KeyChord` / coordinate-less `Scroll`). Multi-step gestures
            // (`Click` glide, `TypeText` chunks, coordinate `Scroll`) snapshot again
            // AFTER actuation so mid-glide / mid-typing frames never satisfy post-capture.
            let pre_frame_version = frames.lock().map(|c| c.version()).unwrap_or(0);
            // Actuate strictly once — never blind retry.
            let mut last_cursor = None;
            let exec_res = driver.execute_with_cursor(epoch, &proposal.action, |pt| {
                last_cursor = Some(pt);
                let (ox, oy) = ensure_overlay_covers_point(&app, pt);
                let _ = app.emit_to(
                    "overlay",
                    CURSOR_EVENT,
                    CursorUpdate {
                        x: pt.x,
                        y: pt.y,
                        gliding: true,
                        following: false,
                        origin_x: ox,
                        origin_y: oy,
                    },
                );
            });
            if let Some(pt) = last_cursor {
                let (ox, oy) = ensure_overlay_covers_point(&app, pt);
                let _ = app.emit_to(
                    "overlay",
                    CURSOR_EVENT,
                    CursorUpdate {
                        x: pt.x,
                        y: pt.y,
                        gliding: false,
                        following: false,
                        origin_x: ox,
                        origin_y: oy,
                    },
                );
                handle.send(Event::SyncCursor(pt));
            }
            match exec_res {
                Ok(()) => {
                    let post_frame_version = frames.lock().map(|c| c.version()).unwrap_or(0);
                    let t_cap = std::time::Instant::now();
                    handle.send(Event::ActionDispatched {
                        epoch,
                        step_id: step_id.clone(),
                    });
                    let mut cap_ms: Option<u64> = None;
                    let mut observed = !strict_verify;
                    let more_queued = handle.snapshot().queued_steps > 0;
                    let visual_fast_gesture = !sync_post
                        && matches!(
                            proposal.action,
                            ActionKind::KeyChord { .. }
                                | ActionKind::TypeText { .. }
                                | ActionKind::Scroll { .. }
                        );
                    if sync_post && is_screen_recording_granted() && !is_secure_event_input_enabled()
                    {
                        let stream_active =
                            frames.lock().map(|c| c.is_stream_active()).unwrap_or(false);
                        if stream_active {
                            if let Some(after) = FrameCache::wait_for_new(
                                &frames,
                                post_frame_version,
                                active_display,
                                std::time::Duration::from_millis(180),
                            ) {
                                if before_hash.is_none_or(|before| after.content_hash() != before) {
                                    observed = true;
                                }
                            } else if strict_verify {
                                if let Ok(after) = capture_display(
                                    active_display,
                                    format!("post-{step_id}-fallback"),
                                    now_ms(),
                                ) {
                                    let changed = before_hash
                                        .is_none_or(|before| after.content_hash() != before);
                                    if let Ok(mut cache) = frames.lock() {
                                        cache.push(after);
                                    }
                                    if changed {
                                        observed = true;
                                    }
                                }
                            }
                        } else {
                            let attempts = if strict_verify { 2 } else { 1 };
                            for attempt in 0..attempts {
                                if stale() {
                                    return;
                                }
                                if let Ok(after) = capture_display(
                                    active_display,
                                    format!("post-{step_id}-{attempt}"),
                                    now_ms(),
                                ) {
                                    let changed = before_hash
                                        .is_none_or(|before| after.content_hash() != before);
                                    if let Ok(mut cache) = frames.lock() {
                                        cache.push(after);
                                    }
                                    if changed {
                                        observed = true;
                                        break;
                                    }
                                }
                                if attempt == 0 && attempts > 1 {
                                    std::thread::sleep(std::time::Duration::from_millis(
                                        UNCHANGED_FRAME_RETRY_MS,
                                    ));
                                }
                            }
                        }
                        cap_ms = Some(t_cap.elapsed().as_millis() as u64);
                    } else if visual_fast_gesture
                        && is_screen_recording_granted()
                        && !is_secure_event_input_enabled()
                    {
                        if more_queued {
                            // Mid-batch keyboard/scroll step (e.g. chained 2048 moves):
                            // skip post-frame wait until the final step of the batch,
                            // keeping a short settle gap for rapid consecutive keystrokes.
                            if matches!(proposal.action, ActionKind::KeyChord { .. }) {
                                std::thread::sleep(std::time::Duration::from_millis(35));
                            }
                        } else {
                            // Wait briefly for the post-move frame BEFORE ActionVerified
                            // so WaitStep/WaitBatch sends the real post-action screen to
                            // Gemini Live immediately (~16-35 ms on SCStream) instead of
                            // the stale pre-action frame. Never fails/pauses on timeout.
                            let stream_active =
                                frames.lock().map(|c| c.is_stream_active()).unwrap_or(false);
                            if stream_active {
                                let wait_after_version = match proposal.action {
                                    ActionKind::KeyChord { .. }
                                    | ActionKind::Scroll { at: None, .. } => pre_frame_version,
                                    _ => post_frame_version,
                                };
                                let _ = FrameCache::wait_for_new(
                                    &frames,
                                    wait_after_version,
                                    active_display,
                                    std::time::Duration::from_millis(90),
                                );
                            } else {
                                std::thread::sleep(std::time::Duration::from_millis(35));
                                if !stale() && !is_secure_event_input_enabled() {
                                    if let Ok(after) = capture_display(
                                        active_display,
                                        format!("fast-{step_id}"),
                                        now_ms(),
                                    ) {
                                        if let Ok(mut cache) = frames.lock() {
                                            cache.push(after);
                                        }
                                    }
                                }
                            }
                            cap_ms = Some(t_cap.elapsed().as_millis() as u64);
                        }
                    }
                    if stale() {
                        return;
                    }
                    if let Some(before_desktop) = click_display {
                        let after_desktop =
                            gemdive_input::capture_desktop_snapshot(before_desktop.display);
                        if gemdive_input::did_trigger_show_desktop(&before_desktop, &after_desktop)
                        {
                            let recovered =
                                gemdive_input::recover_from_show_desktop(&before_desktop);
                            warn!(
                                %step_id,
                                recovered,
                                "macOS Show Desktop detected after click; attempted recovery"
                            );
                            let state = app.state::<AppState>();
                            record_telemetry(
                                &app,
                                &state.telemetry,
                                "desktop_safety",
                                if recovered {
                                    "Recovered from Show Desktop"
                                } else {
                                    "Show Desktop detected"
                                },
                                Some(t_disp.elapsed().as_millis() as u64),
                                recovered,
                                Some(proposal.label.clone()),
                            );
                            if !stale() {
                                fail_or_pause_step(
                                    &handle,
                                    &proposal,
                                    InterruptReason::TargetShifted,
                                    "Click triggered macOS Show Desktop; windows restored — retry on target window",
                                );
                            }
                            return;
                        }
                    }
                    if !observed {
                        fail_or_pause_step(
                            &handle,
                            &proposal,
                            InterruptReason::VerificationFailed,
                            "Screen did not visibly change after action; re-check target",
                        );
                        return;
                    }
                    let state = app.state::<AppState>();
                    let next_completed = state.handle.snapshot().completed_steps as u64 + 1;
                    // Signal ActionVerified BEFORE SQLite checkpoint so disk I/O
                    // never delays ToolResult back to Gemini Live.
                    state.handle.send(Event::ActionVerified {
                        epoch,
                        step_id: step_id.clone(),
                        summary: proposal.expected_result,
                        now_ms: now_ms(),
                    });
                    let disp_ms = t_disp.elapsed().as_millis() as u64;
                    let detail = match cap_ms {
                        Some(c) => format!("cap={c}ms"),
                        None => "fast".into(),
                    };
                    record_telemetry(
                        &app,
                        &state.telemetry,
                        "dispatch",
                        format!("Dispatch: {}", proposal.label),
                        Some(disp_ms),
                        true,
                        Some(detail),
                    );
                    let _ = state.memory.save_checkpoint(&TaskCheckpoint {
                        task_id: proposal.task_id.clone(),
                        revision: proposal.revision,
                        phase: "running".into(),
                        goal: proposal.label.clone(),
                        completed_steps: next_completed,
                        updated_at_ms: now_ms(),
                    });
                    // For non-visual fast actions (Move/Wait), refresh the frame
                    // cache asynchronously only when ScreenCaptureKit isn't active.
                    let sck_on = frames.lock().map(|c| c.is_stream_active()).unwrap_or(false);
                    if !sync_post && !visual_fast_gesture && !sck_on && is_screen_recording_granted()
                    {
                        let bg_frames = Arc::clone(&frames);
                        let bg_id = step_id;
                        std::thread::sleep(std::time::Duration::from_millis(40));
                        if !is_secure_event_input_enabled() {
                            if let Ok(after) =
                                capture_display(active_display, format!("bg-{bg_id}"), now_ms())
                            {
                                if let Ok(mut cache) = bg_frames.lock() {
                                    cache.push(after);
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    warn!(%err, "action dispatch aborted");
                    if !stale() {
                        fail_or_pause_step(
                            &handle,
                            &proposal,
                            InterruptReason::VerificationFailed,
                            format!("Input dispatch failed: {err}"),
                        );
                    }
                }
            }
        });
    }

    fn on_show_consent(&self, _request: ConsentRequest) {
        let app_handle = self.app.clone();
        let active_display = self
            .app
            .try_state::<AppState>()
            .and_then(|s| s.live.active_display_option());
        let bounds = resolve_display_rect(&self.app, active_display);
        let _ = self.app.run_on_main_thread(move || {
            if let Some(win) = app_handle.get_webview_window("consent") {
                if let Some(b) = bounds {
                    let (w, h) = window_logical_rect(&win)
                        .map(|r| (r.width, r.height))
                        .unwrap_or((460.0, 460.0));
                    let (x, y) = centered_origin_for_display(b, w, h);
                    let _ = win.set_position(LogicalPosition::new(x, y));
                } else {
                    let _ = win.center();
                }
                apply_floating_tier(&win, FloatingTier::Consent);
                let _ = win.show();
                let _ = win.set_focus();
            }
        });
    }

    fn on_dismiss_consent(&self) {
        if let Some(win) = self.app.get_webview_window("consent") {
            let _ = win.hide();
        }
    }

    fn on_start_live(&self) {
        if let Some(state) = self.app.try_state::<AppState>() {
            let model = state
                .settings
                .lock()
                .map(|s| s.default_model)
                .unwrap_or(SessionEngine::Live1);
            maybe_autoconnect_live(self.live.clone(), state.handle.clone(), model);
        }
    }

    fn on_stop_live(&self) {
        self.live.stop();
    }

    fn on_flush_audio(&self) {
        self.live.flush_audio();
    }

    fn on_snapshot(&self, snapshot: &TaskSnapshot) {
        let mut enriched = snapshot.clone();
        if let Some(state) = self.app.try_state::<AppState>() {
            if !snapshot.standby
                && !state.live.transmit.load(Ordering::Acquire)
                && snapshot.phase == TaskPhase::Idle
            {
                enriched.status_title = "Push to talk".into();
                enriched.status_subtitle = "Hold your shortcut to speak".into();
            }
            {
                let mut store = state.working.lock().unwrap();
                store.retain_consent(
                    snapshot
                        .pending_consent
                        .as_ref()
                        .map(|r| r.proposal.observation_id.as_str()),
                );
                let task = snapshot.active_brief.as_ref().map(|b| b.task_id.clone());
                if store.task != task {
                    store.notes.clear();
                    store.task = task;
                }
            }
            if snapshot.standby
                || snapshot.mode == Mode::Talk
                || !snapshot.permissions.screen_recording
                || matches!(snapshot.phase, TaskPhase::Stopped | TaskPhase::Verified)
            {
                *state.working.lock().unwrap() = Default::default();
            }
            enrich_snapshot(
                &mut enriched,
                state.acp_available,
                &state.acp_ui,
                &state.live,
                &state.overlay_origin,
            );
            let settings = state
                .settings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            sync_dock_and_overlay_visibility(
                &self.app,
                &enriched,
                &settings,
                &state.hide_dock_gen,
                &state.dock_pinned,
            );
            let is_do = !enriched.standby && enriched.mode == Mode::Do;
            let prev_do = self.was_do_mode.swap(is_do, Ordering::AcqRel);
            self.live.set_do_mode_silent(is_do);
            if !prev_do && is_do {
                self.live.flush_audio();
                if enriched
                    .transcript
                    .as_deref()
                    .is_some_and(|t| t.starts_with("Gem:"))
                {
                    enriched.transcript = None;
                    state.handle.send(Event::SetTranscript(None));
                }
            }
            let is_ready = !enriched.standby
                && enriched.phase == TaskPhase::Ready
                && enriched.active_brief.is_some();
            let prev_ready = self.was_review_ready.swap(is_ready, Ordering::AcqRel);
            if !prev_ready && is_ready {
                move_dock_to_display(&self.app, state.live.active_display_option());
            }
        }
        if let Some(tray) = self.app.tray_by_id("gemdive-tray") {
            let label = if enriched.standby {
                "GemDive · Standby"
            } else if enriched.phase == TaskPhase::Paused {
                "GemDive · Paused"
            } else {
                match enriched.mode {
                    Mode::Talk => "GemDive · Talk",
                    Mode::Watch => "GemDive · Watch",
                    Mode::Do => "GemDive · Do",
                }
            };
            let _ = tray.set_tooltip(Some(label));
        }
        let prev_open = self
            .was_gate_open
            .swap(enriched.gate_open, Ordering::AcqRel);
        if !prev_open
            && enriched.gate_open
            && enriched.mode == Mode::Do
            && enriched.overlay.cursor_visible
        {
            if let Some(pt) = current_cursor_location() {
                let (ox, oy) = ensure_overlay_covers_point(&self.app, pt);
                enriched.overlay.x = pt.x;
                enriched.overlay.y = pt.y;
                enriched.overlay.origin_x = ox;
                enriched.overlay.origin_y = oy;
                if let Some(state) = self.app.try_state::<AppState>() {
                    state.handle.send(Event::SyncCursor(pt));
                }
                let _ = self.app.emit_to(
                    "overlay",
                    CURSOR_EVENT,
                    CursorUpdate {
                        x: pt.x,
                        y: pt.y,
                        gliding: false,
                        following: false,
                        origin_x: ox,
                        origin_y: oy,
                    },
                );
            }
        }
        let _ = self.app.emit(SNAPSHOT_EVENT, &enriched);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn spawn_cancel_acp(
    acp: Arc<tokio::sync::Mutex<Option<AcpSession>>>,
    acp_ui: Arc<Mutex<AcpUiState>>,
    handle: TaskHandle,
) {
    tauri::async_runtime::spawn(async move {
        let prev = acp.lock().await.take();
        if let Some(sess) = prev {
            if let Ok(mut ui) = acp_ui.lock() {
                ui.status_text = Some("Cancellation pending…".into());
            }
            handle.send(Event::RefreshSnapshot);
            sess.cancel().await;
            if let Ok(mut ui) = acp_ui.lock() {
                ui.running = false;
                ui.status_text = Some("Cancelled".into());
            }
            handle.send(Event::RefreshSnapshot);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn try_start_monitor(
    app: &AppHandle,
    handle: &TaskHandle,
    live: &LiveRuntime,
    telemetry: &Arc<TelemetryLog>,
    hold_mode: &Arc<AtomicBool>,
    acp: &Arc<tokio::sync::Mutex<Option<AcpSession>>>,
    acp_ui: &Arc<Mutex<AcpUiState>>,
) -> Option<TakeoverMonitor> {
    let latch = handle.latch().clone();
    let cb_app = app.clone();
    let cb_handle = handle.clone();
    let cb_live = live.clone();
    let cb_tel = Arc::clone(telemetry);
    let cb_acp = Arc::clone(acp);
    let cb_acp_ui = Arc::clone(acp_ui);
    match TakeoverMonitor::start(latch, Arc::clone(hold_mode), move |ev| match ev {
        MonitorEvent::Interrupt { reason, epoch } => {
            if reason == InterruptReason::Escape {
                let snap = cb_handle.snapshot();
                let acp_active = cb_acp_ui.lock().is_ok_and(|u| u.running);
                let active_task = !snap.standby
                    && matches!(
                        snap.phase,
                        TaskPhase::Running | TaskPhase::Paused | TaskPhase::Ready
                    );
                let dock_focused = DOCK_FOCUSED.load(Ordering::Acquire);
                // The dock owns Escape while editing. Its key handler closes the
                // text field first, then stops on a second press.
                if !active_task
                    && (dock_focused || snap.standby)
                    && snap.pending_consent.is_none()
                    && !acp_active
                {
                    return;
                }
            }
            cb_handle.send(Event::Interrupt {
                reason,
                latch_epoch: Some(epoch),
            });
            cb_live.flush_audio();
            record_telemetry(
                &cb_app,
                &cb_tel,
                "interrupt",
                format!("Interrupt ({reason:?})"),
                Some(0),
                true,
                None,
            );
            if reason.is_hard_stop() {
                spawn_cancel_acp(
                    Arc::clone(&cb_acp),
                    Arc::clone(&cb_acp_ui),
                    cb_handle.clone(),
                );
            }
        }
        MonitorEvent::ToggleStandby => cb_handle.send(Event::ToggleStandby),
        MonitorEvent::ActivateFromHold => cb_handle.send(Event::BeginHold),
        MonitorEvent::DeactivateFromHold => cb_handle.send(Event::EndHold),
    }) {
        Ok(mon) => {
            info!(active = mon.is_active(), "global CGEventTap takeover monitor started");
            Some(mon)
        }
        Err(err) => {
            warn!(%err, "takeover monitor not started; will retry after permission refresh");
            None
        }
    }
}

fn enrich_snapshot(
    snap: &mut TaskSnapshot,
    acp_available: bool,
    acp_ui: &Arc<Mutex<AcpUiState>>,
    live: &LiveRuntime,
    overlay_origin: &Arc<Mutex<(f64, f64)>>,
) {
    if let Ok((ox, oy)) = overlay_origin.lock().map(|g| *g) {
        snap.overlay.origin_x = ox;
        snap.overlay.origin_y = oy;
    }
    let ls = live.status();
    snap.live_connected = ls.connected;
    snap.live_connecting = ls.connecting;
    snap.live_model = ls.model.clone();
    snap.live_error = ls.error;
    snap.api_key_configured = keychain::has_api_key();
    if let Some(card) = snap.engines.iter_mut().find(|e| e.id == "duplex-1") {
        if let Some(model) = snap.live_model.as_deref() {
            card.name = if model == "gemini-live-duplex-1" {
                "Gemini Live Duplex 1".into()
            } else if model == MODEL_DECISION_2 {
                "Gemini Decision 2".into()
            } else {
                "Gemini Live 1".into()
            };
        }
        if ls.connected {
            card.status = EngineStatus::Active;
            card.detail = if snap.live_model.as_deref() == Some(MODEL_DECISION_2) {
                "Silent · VAD".into()
            } else if snap.mode == Mode::Talk {
                "Voice".into()
            } else {
                "1 FPS".into()
            };
        } else {
            card.status = EngineStatus::Standby;
            card.detail = if snap.live_error.is_some() {
                "Error".into()
            } else {
                "Idle".into()
            };
        }
    }
    if let Some(req) = snap.pending_consent.as_mut() {
        if req.crop_data_url.is_none() {
            if let Some(target) = req.proposal.target {
                if let Some(frame) = live.frames().lock().ok().and_then(|c| c.latest()) {
                    let scaled = gemdive_core::Rect {
                        x: target.x * frame.meta.scale,
                        y: target.y * frame.meta.scale,
                        width: target.width * frame.meta.scale,
                        height: target.height * frame.meta.scale,
                    };
                    if let Ok(jpeg) = crop_jpeg(&frame, scaled, 24, 80) {
                        req.crop_data_url = Some(format!("data:image/jpeg;base64,{}", B64.encode(jpeg)));
                    }
                }
            }
        }
    }
    if let Ok(ui) = acp_ui.lock() {
        snap.acp_running = ui.running;
        snap.acp_status_text = ui.status_text.clone();
    }
    if let Some(card) = snap.engines.iter_mut().find(|e| e.id == "agy-acp") {
        if snap.acp_running {
            card.status = EngineStatus::Active;
            card.detail = "Running".into();
        } else if acp_available {
            card.status = EngineStatus::Linked;
            card.detail = "Linked".into();
        } else {
            card.status = EngineStatus::Offline;
            card.detail = "Not installed".into();
        }
    }
}

fn maybe_autoconnect_live(
    live: LiveRuntime,
    handle: TaskHandle,
    model: SessionEngine,
) {
    let Some(api_key) = keychain::load_api_key() else {
        return;
    };
    let Some(owner) = live.reserve_idle() else {
        return;
    };
    tauri::async_runtime::spawn(async move {
        let res = match model {
            SessionEngine::Duplex1 => live.connect(LiveModel::Duplex1, api_key, handle.clone(), owner).await,
            SessionEngine::Live1 => live.connect(LiveModel::Live1, api_key, handle.clone(), owner).await,
            SessionEngine::Decision2 => live.connect_decision2(api_key, handle.clone(), owner),
        };
        if let Err(err) = res {
            warn!(%err, "auto-connect to Gemini session failed");
        }
        handle.send(Event::RefreshSnapshot);
    });
}

#[tauri::command]
fn get_snapshot(state: State<'_, AppState>) -> TaskSnapshot {
    let mut snap = state.handle.snapshot();
    enrich_snapshot(
        &mut snap,
        state.acp_available,
        &state.acp_ui,
        &state.live,
        &state.overlay_origin,
    );
    snap
}

#[tauri::command]
fn set_mode(state: State<'_, AppState>, mode: Mode) {
    state.handle.send(Event::SetMode(mode));
}

#[tauri::command]
fn toggle_standby(state: State<'_, AppState>) {
    state.handle.send(Event::ToggleStandby);
}

#[tauri::command]
fn pause_run(state: State<'_, AppState>) {
    state.handle.interrupt_now(InterruptReason::PauseButton);
    state.live.flush_audio();
}

#[tauri::command]
fn stop_run(state: State<'_, AppState>) {
    state.handle.interrupt_now(InterruptReason::StopButton);
    state.live.flush_audio();
    spawn_cancel_acp(
        Arc::clone(&state.acp),
        Arc::clone(&state.acp_ui),
        state.handle.clone(),
    );
}

#[tauri::command]
fn approve_brief(state: State<'_, AppState>, revision: u64, session: Option<bool>) {
    if session == Some(true) {
        if state.live.status().connected {
            state.handle.send(Event::ApproveSession { revision });
        }
    } else {
        state.handle.send(Event::ApproveBrief { revision });
    }
}

// The dock is a "top island": a native frosted-glass window sized exactly to the
// island, centred under the menu bar. It grows downward and stays centred.
const DOCK_MAX_WIDTH: f64 = 640.0;
const DOCK_MIN_WIDTH: f64 = 300.0;
const DOCK_INITIAL_WIDTH: f64 = 420.0;
const DOCK_BASE_HEIGHT: f64 = 48.0;
const DOCK_MAX_HEIGHT: f64 = 460.0;
const DOCK_RADIUS: f64 = 24.0;
const DOCK_TOP_GAP: f64 = 6.0;
const TRAY_WIDTH: f64 = 290.0;

#[tauri::command]
fn set_tray_height(app: AppHandle, height: f64) {
    if let Some(tray) = app.get_webview_window("tray") {
        let new_h = height.clamp(160.0, 680.0).ceil();
        let scale = tray.scale_factor().unwrap_or(2.0);
        if let Ok(size) = tray.outer_size() {
            let old_h = size.height as f64 / scale;
            if (old_h - new_h).abs() < 0.5 {
                return;
            }
        }
        let _ = tray.set_size(LogicalSize::new(TRAY_WIDTH, new_h));
    }
}

#[tauri::command]
fn set_dock_size(app: AppHandle, width: f64, height: f64) {
    let new_w = width.clamp(DOCK_MIN_WIDTH, DOCK_MAX_WIDTH).round();
    let new_h = height.clamp(DOCK_BASE_HEIGHT, DOCK_MAX_HEIGHT).round();
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(dock) = app_handle.get_webview_window("dock") {
            if let Some(cur) = window_logical_rect(&dock) {
                if (cur.width - new_w).abs() < 0.5 && (cur.height - new_h).abs() < 0.5 {
                    return;
                }
                // Keep the top edge fixed and the horizontal centre where it was,
                // clamped inside the containing display so expanding (e.g. plan card)
                // never crosses a monitor seam or clips under separate Spaces.
                let centre_x = cur.x + cur.width / 2.0;
                let raw_x = centre_x - new_w / 2.0;
                let raw_y = cur.y;
                let bounds = display_containing_point(gemdive_core::Point {
                    x: centre_x,
                    y: cur.y + cur.height / 2.0,
                })
                .map(|d| d.bounds)
                .or_else(|| resolve_display_rect(&app_handle, None));
                let (x, y) = match bounds {
                    Some(b) => clamp_dock_origin(raw_x, raw_y, new_w, new_h, b),
                    None => (raw_x, raw_y),
                };
                set_window_frame_quartz(
                    &dock,
                    gemdive_core::Rect {
                        x,
                        y,
                        width: new_w,
                        height: new_h,
                    },
                );
                apply_floating_tier(&dock, FloatingTier::Dock);
            }
        }
    });
}

/// The active captured display (the one Watch and Do capture) in overlay-local
/// logical coordinates, so the overlay can draw the screen-sharing edge glow on it.
#[tauri::command]
fn overlay_capture_rect(app: AppHandle, state: State<'_, AppState>) -> Option<(f64, f64, f64, f64)> {
    let bounds = display_bounds(state.live.active_display_option()).or_else(|| {
        let m = app.primary_monitor().ok().flatten()?;
        let s = m.scale_factor().max(1.0);
        Some(gemdive_core::Rect {
            x: m.position().x as f64 / s,
            y: m.position().y as f64 / s,
            width: m.size().width as f64 / s,
            height: m.size().height as f64 / s,
        })
    })?;
    let (ox, oy) = state.overlay_origin.lock().map(|g| *g).unwrap_or((0.0, 0.0));
    Some((bounds.x - ox, bounds.y - oy, bounds.width, bounds.height))
}

#[tauri::command]
fn resume_run(state: State<'_, AppState>) {
    state.handle.send(Event::Resume);
}

#[tauri::command]
fn decide_consent(
    state: State<'_, AppState>,
    request_id: String,
    approved: bool,
    channel: ApprovalChannel,
) {
    let ts = now_ms();
    if approved {
        state.last_approved_ms.store(ts, Ordering::Release);
    }
    state.handle.send(Event::ConsentDecision {
        request_id,
        approved,
        channel,
        now_ms: ts,
    });
}

#[tauri::command]
fn refresh_permissions(app: AppHandle, state: State<'_, AppState>) {
    let perms = check_permissions();
    state.handle.send(Event::UpdatePermissions(perms));
    if perms.accessibility {
        let mut guard = state.monitor.lock().unwrap_or_else(|e| e.into_inner());
        let needs_upgrade = guard.as_ref().is_none_or(|m| !m.is_active());
        if needs_upgrade {
            *guard = None;
            *guard = try_start_monitor(
                &app,
                &state.handle,
                &state.live,
                &state.telemetry,
                &state.hold_mode,
                &state.acp,
                &state.acp_ui,
            );
        }
    }
}

#[tauri::command]
fn request_accessibility(app: AppHandle, state: State<'_, AppState>) -> bool {
    let granted = request_accessibility_prompt();
    refresh_permissions(app, state);
    granted
}

#[tauri::command]
fn request_screen_recording(app: AppHandle, state: State<'_, AppState>) -> bool {
    let granted = gemdive_input::request_screen_recording();
    refresh_permissions(app, state);
    granted
}

#[tauri::command]
fn request_microphone(app: AppHandle, state: State<'_, AppState>) -> bool {
    let granted = request_microphone_access();
    refresh_permissions(app, state);
    granted
}

#[tauri::command]
fn open_privacy_settings(pane: String) -> Result<(), String> {
    let url = match pane.as_str() {
        "accessibility" => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
        }
        "screen" => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
        }
        "microphone" => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
        }
        _ => return Err("Unsupported privacy settings pane".into()),
    };
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(url)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
    }
    Ok(())
}

#[tauri::command]
fn show_permission_helper(app: AppHandle, pane: String) -> Result<(), String> {
    let normalized = match pane.as_str() {
        "accessibility" | "screen" => pane,
        _ => return Err("Unsupported permission helper pane".into()),
    };
    let Some(win) = app.get_webview_window("perm-helper") else {
        return Err("Permission helper window unavailable".into());
    };
    const HELPER_W: f64 = 328.0;
    const HELPER_H: f64 = 166.0;
    let (mon_x, mon_y, mon_h) = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| {
            let s = m.scale_factor().max(1.0);
            let wa = m.work_area();
            (
                wa.position.x as f64 / s,
                wa.position.y as f64 / s,
                wa.size.height as f64 / s,
            )
        })
        .unwrap_or((0.0, 25.0, 860.0));
    let _ = win.set_size(LogicalSize::new(HELPER_W, HELPER_H));
    let _ = win.set_position(LogicalPosition::new(
        mon_x + 28.0,
        mon_y + ((mon_h - HELPER_H) / 2.0).max(24.0),
    ));
    let _ = win.emit("gemdive://perm-helper-pane", normalized);
    let _ = win.show();
    Ok(())
}

#[tauri::command]
fn hide_permission_helper(app: AppHandle) {
    if let Some(win) = app.get_webview_window("perm-helper") {
        let _ = win.hide();
    }
}

#[tauri::command]
fn start_app_drag(window: tauri::WebviewWindow) -> Result<(), String> {
    drag::start_app_drag(&window)
}

#[tauri::command]
fn reveal_app_in_finder() -> Result<(), String> {
    drag::reveal_in_finder()
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    const ALLOWED: &[&str] = &[
        "https://aistudio.google.com/apikey",
        "https://developers.google.com/profile/help/benefits",
        "https://aistudio.google.com/docs/billing",
    ];
    if !ALLOWED.contains(&url.as_str()) {
        return Err("URL is not in the GemDive allowlist".into());
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(&url)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn open_onboarding(app: AppHandle) {
    activate_and_focus(&app, "onboarding", true);
    if let Some(tray) = app.get_webview_window("tray") {
        let _ = tray.hide();
    }
}

#[tauri::command]
fn hide_onboarding(app: AppHandle, state: State<'_, AppState>) {
    let _ = state.memory.set_setting("onboarding_dismissed", "1");
    if let Some(win) = app.get_webview_window("onboarding") {
        let _ = win.hide();
    }
}

#[allow(clippy::too_many_arguments)]
fn register_configured_shortcut(
    app: &AppHandle,
    shortcut: &str,
    hold_mode: Arc<AtomicBool>,
    handle: TaskHandle,
    telemetry: Arc<TelemetryLog>,
    status_slot: &Arc<Mutex<String>>,
) -> String {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    let label = format_shortcut_label(shortcut);
    let label_cb = label.clone();
    let app_cb = app.clone();
    let pressed = AtomicBool::new(false);
    let held = AtomicBool::new(false);
    let res = gs.on_shortcut(shortcut, move |_app, _sc, event| {
        if let Some(state) = app_cb.try_state::<AppState>() {
            if state.settings.lock().unwrap().hotkey_mode == HotkeyMode::Push {
                let down = event.state() == ShortcutState::Pressed;
                state.live.transmit.store(down, Ordering::Release);
                if down && !pressed.swap(true, Ordering::AcqRel) && handle.snapshot().standby {
                    handle.send(Event::ToggleStandby);
                }
                if !down {
                    pressed.store(false, Ordering::Release);
                }
                handle.send(Event::RefreshSnapshot);
                return;
            }
        }
        let (action, label) = match event.state() {
            ShortcutState::Pressed => {
                if pressed.swap(true, Ordering::AcqRel) {
                    return;
                }
                if hold_mode.load(Ordering::Acquire) {
                    held.store(true, Ordering::Release);
                    (Event::BeginHold, "Hold start")
                } else {
                    (Event::ToggleStandby, "Toggle")
                }
            }
            ShortcutState::Released => {
                pressed.store(false, Ordering::Release);
                if !held.swap(false, Ordering::AcqRel) {
                    return;
                }
                (Event::EndHold, "Hold release")
            }
        };
        let started = std::time::Instant::now();
        handle.send(action);
        record_telemetry(
            &app_cb,
            &telemetry,
            "hotkey",
            format!("{label_cb} → {label}"),
            Some(started.elapsed().as_millis() as u64),
            true,
            None,
        );
    });

    let msg = match res {
        Ok(()) => {
            info!(%shortcut, "global shortcut registered");
            format!("Active ({label})")
        }
        Err(err) => {
            warn!(%shortcut, %err, "failed to register global shortcut");
            format!("Could not bind {label}: {err} — pick another shortcut.")
        }
    };
    *status_slot.lock().unwrap_or_else(|e| e.into_inner()) = msg.clone();
    msg
}

#[tauri::command]
fn get_hotkey_status(state: State<'_, AppState>) -> String {
    state
        .hotkey_status
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

#[tauri::command]
async fn test_live_voice(state: State<'_, AppState>) -> Result<(), String> {
    let settings = state
        .settings
        .lock()
        .map_err(|_| "Settings unavailable")?
        .clone();
    if !settings.voice_enabled || settings.voice_volume <= 0.0 {
        return Err("Enable voice replies and raise the volume in Settings → Voice & AI.".into());
    }
    let cfg = gemdive_gemini::live::LiveConfig {
        model: match settings.default_model {
            SessionEngine::Duplex1 => LiveModel::Duplex1,
            SessionEngine::Live1 | SessionEngine::Decision2 => LiveModel::Live1,
        },
        api_key: keychain::load_api_key().ok_or("Save your Gemini API key first")?,
        voice: settings.voice_name,
        language: settings.voice_language,
        thinking_level: Some(settings.thinking_level),
        ..Default::default()
    };
    let result = state.live.test_greeting(cfg, settings.voice_volume).await;
    state.handle.send(Event::RefreshSnapshot);
    result
}

#[tauri::command]
async fn test_audio_output(state: State<'_, AppState>) -> Result<String, String> {
    let vol = state
        .settings
        .lock()
        .map(|s| if s.voice_enabled { s.voice_volume } else { 0.0 })
        .unwrap_or(1.0);
    if vol <= 0.0 {
        return Err("Voice replies are muted or volume is 0%.".into());
    }
    tokio::task::spawn_blocking(move || gemdive_audio::play_test_chime(vol))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> AppSettings {
    state
        .settings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn apply_content_protection(app: &AppHandle, allow_screenshots: bool) {
    let protected = !allow_screenshots;
    for label in ["dock", "overlay"] {
        if let Some(win) = app.get_webview_window(label) {
            let _ = win.set_content_protected(protected);
        }
    }
}

#[tauri::command]
fn update_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    mut settings: AppSettings,
) -> AppSettings {
    settings.auto_hide_delay_ms = settings.auto_hide_delay_ms.clamp(1_000, 60_000);
    settings.voice_volume = settings.voice_volume.clamp(0.0, 1.0);
    if settings.voice_name.trim().is_empty() {
        settings.voice_name = "Fola".into();
    }
    if settings.voice_language.trim().is_empty() {
        settings.voice_language = "en-US".into();
    }
    if !matches!(settings.thinking_level.as_str(), "minimal" | "low" | "medium" | "high") {
        settings.thinking_level = "minimal".into();
    }
    if !matches!(
        settings.hotkey_shortcut.as_str(),
        "Control+Space" | "Alt+Space" | "Alt+KeyG" | "Super+Shift+KeyG"
    ) {
        settings.hotkey_shortcut = default_hotkey_shortcut();
    }
    let prev_shortcut = state
        .settings
        .lock()
        .map(|s| s.hotkey_shortcut.clone())
        .unwrap_or_default();
    if settings.hotkey_mode != state.settings.lock().unwrap().hotkey_mode
        || settings.hotkey_shortcut != prev_shortcut
    {
        state
            .live
            .transmit
            .store(settings.hotkey_mode != HotkeyMode::Push, Ordering::Release);
    }
    settings.save(&state.memory);
    state
        .hold_mode
        .store(settings.hotkey_mode == HotkeyMode::Hold, Ordering::Release);
    if settings.hotkey_shortcut != prev_shortcut {
        state.handle.send(Event::EndHold);
        register_configured_shortcut(
            &app,
            &settings.hotkey_shortcut,
            Arc::clone(&state.hold_mode),
            state.handle.clone(),
            Arc::clone(&state.telemetry),
            &state.hotkey_status,
        );
    }
    state
        .live
        .set_audio_output(settings.voice_enabled, settings.voice_volume);
    state.live.set_voice_prefs(settings.to_voice_prefs());
    state.telemetry.set_persist_enabled(settings.persist_telemetry);
    apply_content_protection(&app, settings.allow_screenshots);
    *state.settings.lock().unwrap_or_else(|e| e.into_inner()) = settings.clone();
    let snap = state.handle.snapshot();
    sync_dock_and_overlay_visibility(
        &app,
        &snap,
        &settings,
        &state.hide_dock_gen,
        &state.dock_pinned,
    );
    let _ = app.emit(SETTINGS_EVENT, &settings);
    settings
}

#[tauri::command]
fn get_telemetry(state: State<'_, AppState>) -> TelemetrySnapshot {
    state.telemetry.snapshot()
}

#[tauri::command]
fn clear_telemetry(app: AppHandle, state: State<'_, AppState>) {
    state.telemetry.clear();
    let _ = app.emit(TELEMETRY_EVENT, &state.telemetry.snapshot());
}

#[tauri::command]
fn get_diagnostics_status(state: State<'_, AppState>) -> DiagnosticsStatus {
    state.telemetry.diagnostics_status()
}

#[tauri::command]
fn export_diagnostics_bundle(
    state: State<'_, AppState>,
) -> Result<DiagnosticsExportResult, String> {
    state
        .telemetry
        .export_diagnostics_bundle(env!("CARGO_PKG_VERSION"))
}

#[tauri::command]
fn reveal_diagnostics_folder(state: State<'_, AppState>) -> Result<(), String> {
    let dir = state
        .telemetry
        .log_dir()
        .unwrap_or_else(telemetry::default_app_log_dir);
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(&dir)
            .spawn()
            .map_err(|e| format!("Failed to open logs folder: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn open_settings(app: AppHandle, tab: Option<String>) {
    if let Some(win) = app.get_webview_window("settings") {
        if let Some(t) = tab {
            let _ = win.emit("gemdive://settings-tab", t);
        }
    }
    activate_and_focus(&app, "settings", true);
    if let Some(tray) = app.get_webview_window("tray") {
        let _ = tray.hide();
    }
}

#[tauri::command]
fn set_dock_pinned(app: AppHandle, state: State<'_, AppState>, pinned: bool) {
    state.dock_pinned.store(pinned, Ordering::Release);
    let settings = state
        .settings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut snap = state.handle.snapshot();
    enrich_snapshot(
        &mut snap,
        state.acp_available,
        &state.acp_ui,
        &state.live,
        &state.overlay_origin,
    );
    sync_dock_and_overlay_visibility(
        &app,
        &snap,
        &settings,
        &state.hide_dock_gen,
        &state.dock_pinned,
    );
}

#[tauri::command]
fn dismiss_dock(app: AppHandle, state: State<'_, AppState>) {
    state.dock_pinned.store(false, Ordering::Release);
    state.hide_dock_gen.fetch_add(1, Ordering::AcqRel);
    if let Some(dock) = app.get_webview_window("dock") {
        let _ = dock.hide();
    }
}

#[tauri::command]
fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
fn get_pending_update(state: State<'_, AppState>) -> Option<UpdateInfo> {
    state
        .pending_update
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

async fn run_update_check(
    app: &AppHandle,
    pending_slot: &Arc<Mutex<Option<UpdateInfo>>>,
) -> Result<Option<UpdateInfo>, String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let Some(update) = updater.check().await.map_err(|e| e.to_string())? else {
        *pending_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return Ok(None);
    };
    let info = UpdateInfo {
        version: update.version.clone(),
        current_version: update.current_version.clone(),
        date: update.date.map(|d| d.to_string()),
        notes: update
            .body
            .clone()
            .filter(|b| !b.trim().is_empty())
            .unwrap_or_else(|| "No release notes provided for this version.".into()),
    };
    *pending_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(info.clone());
    let _ = app.emit(UPDATE_AVAILABLE_EVENT, &info);
    Ok(Some(info))
}

#[tauri::command]
async fn check_for_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<UpdateInfo>, String> {
    let slot = Arc::clone(&state.pending_update);
    run_update_check(&app, &slot).await
}

#[tauri::command]
async fn install_update(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let Some(update) = updater.check().await.map_err(|e| e.to_string())? else {
        return Err("GemDive is already up to date.".into());
    };
    let downloaded = Arc::new(AtomicU64::new(0));
    let dl_ref = Arc::clone(&downloaded);
    let app_prog = app.clone();
    let app_done = app.clone();
    update
        .download_and_install(
            move |chunk_len, content_len| {
                let total_dl = dl_ref.fetch_add(chunk_len as u64, Ordering::Relaxed)
                    + chunk_len as u64;
                let _ = app_prog.emit(
                    UPDATE_PROGRESS_EVENT,
                    &UpdateProgress {
                        downloaded: total_dl,
                        total: content_len,
                        done: false,
                    },
                );
            },
            move || {
                let _ = app_done.emit(
                    UPDATE_PROGRESS_EVENT,
                    &UpdateProgress {
                        downloaded: 0,
                        total: None,
                        done: true,
                    },
                );
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    state.telemetry.mark_clean_exit();
    app.restart();
}

#[tauri::command]
fn quit_app(app: AppHandle, state: State<'_, AppState>) {
    state.telemetry.mark_clean_exit();
    app.exit(0);
}

#[tauri::command]
async fn connect_live(state: State<'_, AppState>, model: Option<SessionEngine>) -> Result<String, String> {
    let api_key = keychain::load_api_key()
        .ok_or_else(|| "Save your Gemini API key in Setup or set GEMINI_API_KEY".to_string())?;
    let chosen = model.unwrap_or_else(|| {
        state
            .settings
            .lock()
            .map(|s| s.default_model)
            .unwrap_or(SessionEngine::Live1)
    });
    let owner = state
        .live
        .reserve_idle()
        .ok_or("Live session already active")?;
    state.handle.send(Event::Wake);
    let res = match chosen {
        SessionEngine::Duplex1 => state.live.connect(LiveModel::Duplex1, api_key, state.handle.clone(), owner).await,
        SessionEngine::Live1 => state.live.connect(LiveModel::Live1, api_key, state.handle.clone(), owner).await,
        SessionEngine::Decision2 => state.live.connect_decision2(api_key, state.handle.clone(), owner),
    };
    state.handle.send(Event::RefreshSnapshot);
    res
}

#[tauri::command]
fn disconnect_live(state: State<'_, AppState>) {
    state.live.stop();
    state.handle.send(Event::EnterStandby);
    state.handle.send(Event::RefreshSnapshot);
}

#[tauri::command]
async fn send_typed_turn(state: State<'_, AppState>, text: String) -> Result<(), String> {
    if let Some(LocalCommand::Interrupt(reason)) = parse_local_command(&text) {
        state.handle.interrupt_now(reason);
        return Ok(());
    }
    let api_key = keychain::load_api_key()
        .ok_or_else(|| "Save your Gemini API key in Setup or set GEMINI_API_KEY".to_string())?;
    state
        .live
        .send_typed_turn(text, api_key, state.handle.clone())
        .await
}

#[tauri::command]
fn has_api_key() -> bool {
    keychain::has_api_key()
}

#[tauri::command]
fn api_key_status() -> ApiKeyStatus {
    keychain::api_key_status()
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct VerifyKeyResult {
    ok: bool,
    models_found: usize,
    message: String,
    is_network_error: bool,
}

#[tauri::command]
async fn verify_api_key(key: Option<String>) -> VerifyKeyResult {
    let candidate = match key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
        Some(k) => k,
        None => match keychain::load_api_key() {
            Some(k) => k,
            None => {
                return VerifyKeyResult {
                    ok: false,
                    models_found: 0,
                    message: "No API key provided or saved yet.".into(),
                    is_network_error: false,
                };
            }
        },
    };
    match verify_gemini_key(&candidate).await {
        Ok(count) => VerifyKeyResult {
            ok: true,
            models_found: count,
            message: format!("Verified with Google AI ({count}+ models accessible)."),
            is_network_error: false,
        },
        Err(gemdive_gemini::GeminiError::InvalidApiKey(detail)) => VerifyKeyResult {
            ok: false,
            models_found: 0,
            message: format!("Invalid key: {detail}"),
            is_network_error: false,
        },
        Err(err) => VerifyKeyResult {
            ok: false,
            models_found: 0,
            message: format!("Could not reach Google AI: {err}"),
            is_network_error: true,
        },
    }
}

#[tauri::command]
fn save_api_key(state: State<'_, AppState>, key: String) -> Result<ApiKeyStatus, String> {
    keychain::save_api_key(&key)?;
    state.handle.send(Event::RefreshSnapshot);
    Ok(keychain::api_key_status())
}

#[tauri::command]
fn delete_api_key(state: State<'_, AppState>) -> Result<(), String> {
    keychain::delete_api_key()?;
    state.handle.send(Event::RefreshSnapshot);
    Ok(())
}

#[tauri::command]
async fn select_target_with_decision2(
    app: AppHandle,
    state: State<'_, AppState>,
    goal: String,
) -> Result<String, String> {
    let api_key = keychain::load_api_key()
        .ok_or_else(|| "Save your Gemini API key in Setup or set GEMINI_API_KEY".to_string())?;
    if !check_permissions().screen_recording {
        return Err("Grant Screen Recording permission first".into());
    }
    if is_secure_event_input_enabled() {
        return Err("Skipped: secure input field is active".into());
    }
    let controls = tauri::async_runtime::spawn_blocking(|| collect_visible_controls(24))
        .await
        .map_err(|e| e.to_string())?;
    if controls.is_empty() {
        return Ok("uncertain".into());
    }

    let snap = state.handle.snapshot();
    let ts = now_ms();
    let frame_id = format!("d2-{ts}");
    let active_display = state.live.active_display_option();
    let cached = state
        .live
        .frames()
        .lock()
        .ok()
        .and_then(|c| c.get_fresh_for(ts, active_display));
    let frame = match cached {
        Some(f) => f,
        None => {
            let fid = frame_id.clone();
            let f = tauri::async_runtime::spawn_blocking(move || {
                capture_display(active_display, fid, ts)
            })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            if let Ok(mut guard) = state.live.frames().lock() {
                guard.push(f)
            } else {
                Arc::new(f)
            }
        }
    };

    let boxes: Vec<MarkedBox> = controls
        .iter()
        .enumerate()
        .map(|(i, c)| MarkedBox {
            id: (i + 1) as u32,
            rect: gemdive_core::Rect {
                x: (c.rect.x - frame.meta.crop.x) * frame.meta.scale,
                y: (c.rect.y - frame.meta.crop.y) * frame.meta.scale,
                width: c.rect.width * frame.meta.scale,
                height: c.rect.height * frame.meta.scale,
            },
        })
        .collect();
    let marked = render_marked_copy(&frame, &boxes);
    let jpeg = marked
        .encode_jpeg(LIVE_MAX_LONG_EDGE, LIVE_JPEG_QUALITY)
        .map_err(|e| e.to_string())?;

    let set = CandidateSet {
        task: goal,
        revision: snap.revision,
        epoch: snap.epoch,
        frame_id,
        controls: controls
            .iter()
            .enumerate()
            .map(|(i, c)| CandidateControl {
                id: (i + 1).to_string(),
                label: c.title.clone(),
                context: c.role.clone(),
            })
            .collect(),
    };

    let t_d2 = now_ms();
    let candidate_count = set.controls.len();
    let result = match rank_candidates(&api_key, &set, &jpeg).await {
        Ok(res) => res,
        Err(e) => {
            let msg = e.to_string();
            record_telemetry(
                &app,
                &state.telemetry,
                "decision2",
                format!("Decision 2 ({candidate_count} candidates)"),
                Some(now_ms().saturating_sub(t_d2)),
                false,
                Some(msg.clone()),
            );
            return Err(msg);
        }
    };
    let d2_dur = now_ms().saturating_sub(t_d2);
    let _ = state.memory.record_usage(&UsageEntry {
        request_id: format!("d2-{ts}"),
        model: MODEL_DECISION_2.into(),
        duplex_seconds: 0,
        input_tokens: result.usage.input_tokens,
        output_tokens: 0,
        recorded_at_ms: now_ms(),
    });

    // Reject if the task epoch/revision moved while waiting for Decision 2.
    let current = state.handle.snapshot();
    if current.epoch != result.epoch || current.revision != result.revision {
        record_telemetry(
            &app,
            &state.telemetry,
            "decision2",
            format!("Decision 2 ({candidate_count} candidates)"),
            Some(d2_dur),
            true,
            Some("stale · discarded".into()),
        );
        return Ok("stale".into());
    }

    let verdict = result.evaluate(
        DEFAULT_MIN_CONFIDENCE,
        DEFAULT_MIN_MARGIN,
        DEFAULT_BLOCKED_THRESHOLD,
    );
    let outcome = match &verdict {
        Verdict::Selected(id) => format!("selected #{id} · {} in", result.usage.input_tokens),
        Verdict::Blocked => format!("blocked · {} in", result.usage.input_tokens),
        Verdict::Uncertain => format!("uncertain · {} in", result.usage.input_tokens),
    };
    record_telemetry(
        &app,
        &state.telemetry,
        "decision2",
        format!("Decision 2 ({candidate_count} candidates)"),
        Some(d2_dur),
        true,
        Some(outcome),
    );
    match verdict {
        Verdict::Selected(id) => {
            if let Ok(idx) = id.parse::<usize>() {
                if let Some(ctrl) = controls.get(idx.saturating_sub(1)) {
                    state.handle.send(Event::PreviewTarget {
                        epoch: current.epoch,
                        revision: current.revision,
                        label: format!("Click “{}”", ctrl.title),
                        rect: ctrl.rect,
                        at: ctrl.rect.center(),
                    });
                    return Ok(format!("selected:{}", ctrl.title));
                }
            }
            Ok("uncertain".into())
        }
        Verdict::Blocked => Ok("blocked".into()),
        Verdict::Uncertain => Ok("uncertain".into()),
    }
}

#[derive(Default, Debug, serde::Serialize)]
pub(crate) struct PlanReport {
    pub submitted: usize,
    pub acknowledged: usize,
    pub failed: usize,
}

pub(crate) async fn run_hydrogen_plan(
    app: &AppHandle,
    goal: String,
    context: Option<String>,
) -> Result<PlanReport, String> {
    let state = app.state::<AppState>();
    use gemdive_gemini::planner::Planner;
    let configured = state
        .settings
        .lock()
        .unwrap()
        .local_planner
        .trim()
        .to_owned();
    let local = (!configured.is_empty()).then_some(configured);
    let key = if local.is_none() {
        keychain::load_api_key()
    } else {
        None
    };
    let planner = match local.as_ref() {
        Some(model) => Planner::Ollama(model.clone()),
        None => Planner::Gemini(key.as_deref().ok_or("Missing Gemini API key")?),
    };
    let provider = local.as_deref().unwrap_or(MODEL_HYDROGEN_4);
    if !state.handle.snapshot().gate_open || is_secure_event_input_enabled() {
        return Err("No approved desktop task".into());
    }
    if !check_permissions().screen_recording {
        return Err("Grant Screen Recording permission before escalating to Hydrogen".into());
    }
    let run = state.handle.begin_planning();
    let initial = state.handle.snapshot();
    let mut report = PlanReport::default();
    let mut previous = None;
    let mut context = context;
    for _ in 0..3 {
        let snap = state.handle.snapshot();
        if !state.handle.latch().allows(initial.epoch)
            || snap.epoch != initial.epoch
            || snap.revision != initial.revision
            || is_secure_event_input_enabled()
        {
            break;
        }
        static OBS: AtomicU64 = AtomicU64::new(0);
        let obs_id = format!("h-obs-{}", OBS.fetch_add(1, Ordering::Relaxed));
        let active_display = state.live.active_display_option();
        let Some(observation) = observations::settled(active_display, obs_id.clone()).await else {
            if report.submitted > 0 {
                break;
            }
            return Err("Unable to obtain a stable screen".into());
        };
        let frame = &observation.frame;
        let meta = frame.meta.clone();
        if previous == Some(frame.content_hash()) {
            break;
        }
        previous = Some(frame.content_hash());
        let jpeg = frame.encode_live_jpeg().map_err(|e| e.to_string())?;
        if !state.handle.latch().allows(snap.epoch)
            || is_secure_event_input_enabled()
            || !is_screen_recording_granted()
        {
            break;
        }
        state
            .working
            .lock()
            .unwrap()
            .insert(obs_id.clone(), observation);
        let req = HydrogenRequest {
            goal: goal.clone(),
            context: context.clone(),
            screenshot_jpeg: (*jpeg).clone(),
            task_id: snap
                .active_brief
                .as_ref()
                .ok_or("Missing approved task")?
                .task_id
                .clone(),
            revision: snap.revision,
            epoch: snap.epoch,
            observation_id: obs_id.clone(),
        };
        let t_h = now_ms();
        let planned = tokio::select! {
            biased;
            _=run.cancelled()=>return Err("Task changed during planning".into()),
            result=planner.plan(&req)=>result,
        };
        let resp = match planned {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                record_telemetry(
                    app,
                    &state.telemetry,
                    "hydrogen",
                    "Hydrogen escalation",
                    Some(now_ms().saturating_sub(t_h)),
                    false,
                    Some(msg.clone()),
                );
                if report.submitted > 0 {
                    break;
                }
                return Err(msg);
            }
        };
        record_telemetry(
            app,
            &state.telemetry,
            "hydrogen",
            format!("{provider} ({} actions)", resp.actions.len()),
            Some(now_ms().saturating_sub(t_h)),
            true,
            Some(format!(
                "{} in / {} out",
                resp.usage.input_tokens, resp.usage.output_tokens
            )),
        );
        let _ = state.memory.record_usage(&UsageEntry {
            request_id: if resp.interaction_id.is_empty() {
                format!("h-{}", now_ms())
            } else {
                resp.interaction_id.clone()
            },
            model: provider.into(),
            duplex_seconds: 0,
            input_tokens: resp.usage.input_tokens,
            output_tokens: resp.usage.output_tokens,
            recorded_at_ms: now_ms(),
        });

        let requested = resp.actions.len();
        let mut batch = Vec::new();
        for planned in resp.actions {
            let action = match planned.action {
                DesktopAction::Move { x, y } => ActionKind::Move {
                    to: meta.normalized_to_display(x, y),
                },
                DesktopAction::Click { x, y } => ActionKind::Click {
                    at: meta.normalized_to_display(x, y),
                },
                DesktopAction::DoubleClick { x, y } => ActionKind::DoubleClick {
                    at: meta.normalized_to_display(x, y),
                },
                DesktopAction::Scroll { dx, dy } => ActionKind::Scroll { dx, dy, at: None },
                DesktopAction::TypeText { text } => ActionKind::TypeText { text },
                DesktopAction::KeyCombination { keys } => {
                    if let Some((last, mods)) = keys.split_last() {
                        ActionKind::KeyChord {
                            key: last.clone(),
                            modifiers: mods.to_vec(),
                        }
                    } else {
                        continue;
                    }
                }
                DesktopAction::Wait { ms } => ActionKind::Wait { ms },
                DesktopAction::Screenshot => break,
            };
            let effect = if planned.requires_confirmation {
                EffectKind::Confirm
            } else {
                EffectKind::Edit
            };
            let mut proposal = Proposal {
                task_id: req.task_id.clone(),
                revision: snap.revision,
                epoch: snap.epoch,
                step_id: format!("{obs_id}-{}", planned.call_id),
                observation_id: obs_id.clone(),
                label: planned.intent.clone(),
                target: None,
                action,
                effect,
                expected_result: planned.intent,
            };
            proposal.effect = gemdive_core::guard::classify(&proposal);
            // The rest of the response is speculative after any navigation or consent.
            let boundary = proposal.effect.requires_consent()
                || !matches!(
                    proposal.action,
                    ActionKind::Move { .. } | ActionKind::Wait { .. }
                );
            batch.push(proposal);
            if boundary {
                break;
            }
        }
        if batch.is_empty() {
            if requested > 0 {
                record_telemetry(
                    app,
                    &state.telemetry,
                    "hydrogen",
                    format!("{provider} (no-op)"),
                    Some(now_ms().saturating_sub(t_h)),
                    false,
                    Some("non-actionable response (e.g. screenshot)".into()),
                );
            }
            break;
        }
        let current = state.handle.snapshot();
        validate_batch(&batch, current.epoch, current.revision).map_err(|e| e.to_string())?;
        if !state.handle.latch().allows(snap.epoch) {
            return Err("Task interrupted".into());
        }
        let last = batch.last().unwrap();
        let reobserve = batch.len() < requested
            && !last.effect.requires_consent()
            && matches!(
                last.action,
                ActionKind::Click { .. } | ActionKind::Scroll { .. }
            );
        let timeout = if last.effect.requires_consent() {
            65
        } else {
            20
        };
        for proposal in batch {
            if !state.handle.latch().allows(initial.epoch) {
                return Ok(report);
            }
            let id = proposal.step_id.clone();
            let rx = state.handle.subscribe();
            report.submitted += 1;
            state.handle.send(Event::SubmitProposal {
                proposal,
                now_ms: now_ms(),
                target_context: provider.into(),
            });
            let result =
                live_bridge::step_result(rx, snap.epoch, id, Duration::from_secs(timeout)).await;
            if result["ok"] != true {
                report.failed += 1;
                // Only pause if the step timed out or left a zombie active step in the scheduler;
                // clean recoverable ActionFailed steps keep the run armed.
                let timed_out_or_stuck =
                    result["timed_out"] == true || state.handle.snapshot().executing;
                if timed_out_or_stuck && state.handle.latch().allows(snap.epoch) {
                    state
                        .handle
                        .interrupt_now(InterruptReason::VerificationFailed);
                }
                return Ok(report);
            }
            report.acknowledged += 1;
        }
        let submitted = report.acknowledged;
        if !reobserve {
            break;
        }
        context = Some(format!(
            "{}
{submitted} inputs were dispatched. Inspect the current screen. Never repeat a prior side effect.",
            context.as_deref().unwrap_or_default()
        ));
    }
    Ok(report)
}

#[tauri::command]
async fn escalate_hydrogen(
    app: AppHandle,
    goal: String,
    context: Option<String>,
) -> Result<PlanReport, String> {
    run_hydrogen_plan(&app, goal, context).await
}

#[tauri::command]
fn acp_status(state: State<'_, AppState>) -> bool {
    state.acp_available
}

#[tauri::command]
async fn list_mcp_servers(
    state: State<'_, AppState>,
) -> Result<Vec<gemdive_mcp::McpServerSummary>, String> {
    Ok(state.mcp.server_summaries().await)
}

#[tauri::command]
async fn reload_mcp_servers(
    state: State<'_, AppState>,
) -> Result<Vec<gemdive_mcp::McpServerSummary>, String> {
    let _ = state.mcp.reload_default().await;
    Ok(state.mcp.server_summaries().await)
}

#[tauri::command]
fn list_skills(state: State<'_, AppState>) -> Result<Vec<gemdive_core::SavedSkill>, String> {
    state.memory.list_skills(100).map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_skill(state: State<'_, AppState>, name: String) -> Result<bool, String> {
    state.memory.delete_skill(&name).map_err(|e| e.to_string())
}

#[tauri::command]
fn list_memories(state: State<'_, AppState>) -> Result<Vec<gemdive_core::MemoryEntry>, String> {
    state.memory.list_memories(100).map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_memory(state: State<'_, AppState>, key: String) -> Result<bool, String> {
    state.memory.delete_memory(&key).map_err(|e| e.to_string())
}

#[tauri::command]
async fn ocr_screen_region(
    state: State<'_, AppState>,
    region: Option<gemdive_core::Rect>,
) -> Result<Vec<String>, String> {
    if !check_permissions().screen_recording {
        return Err("Grant Screen Recording permission first".into());
    }
    let ts = now_ms();
    let active_display = state.live.active_display_option();
    let cached = state
        .live
        .frames()
        .lock()
        .ok()
        .and_then(|c| c.get_fresh_for(ts, active_display));
    let frame = match cached {
        Some(f) => f,
        None => {
            let f = tauri::async_runtime::spawn_blocking(move || {
                capture_display(active_display, format!("ocr-{ts}"), ts)
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
            if let Ok(mut guard) = state.live.frames().lock() {
                guard.push(f)
            } else {
                Arc::new(f)
            }
        }
    };
    let scaled = region.map(|r| gemdive_core::Rect {
        x: (r.x - frame.meta.crop.x) * frame.meta.scale,
        y: (r.y - frame.meta.crop.y) * frame.meta.scale,
        width: r.width * frame.meta.scale,
        height: r.height * frame.meta.scale,
    });
    tauri::async_runtime::spawn_blocking(move || recognize_text(&frame, scaled))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn delegate_coding_task(
    state: State<'_, AppState>,
    workspace: String,
    prompt: String,
) -> Result<AcpSessionInfo, String> {
    let rev = state.handle.snapshot().revision;
    let (sess, mut events) = AcpSession::start(&PathBuf::from(workspace), rev)
        .await
        .map_err(|e| e.to_string())?;
    sess.send_prompt(&prompt).await.map_err(|e| e.to_string())?;
    let info = sess.info();
    {
        let mut guard = state.acp.lock().await;
        if let Some(prev) = guard.take() {
            prev.cancel().await;
        }
        *guard = Some(sess);
    }
    if let Ok(mut ui) = state.acp_ui.lock() {
        ui.running = true;
        ui.status_text = Some("Running…".into());
    }
    state.handle.send(Event::RefreshSnapshot);

    let acp_ui = Arc::clone(&state.acp_ui);
    let handle = state.handle.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(ev) = events.recv().await {
            if let Ok(mut ui) = acp_ui.lock() {
                match ev {
                    AcpEvent::Progress(msg) => ui.status_text = Some(msg),
                    AcpEvent::PermissionRequest { description, .. } => {
                        ui.status_text = Some(format!("Needs permission: {description}"));
                    }
                    AcpEvent::Error(err) => ui.status_text = Some(format!("Error: {err}")),
                    AcpEvent::CancelPending => ui.status_text = Some("Cancellation pending…".into()),
                    AcpEvent::Cancelled => {
                        ui.running = false;
                        ui.status_text = Some("Cancelled".into());
                    }
                    AcpEvent::Exited(code) => {
                        ui.running = false;
                        ui.status_text = Some(match code {
                            Some(0) => "Completed".into(),
                            Some(c) => format!("Exited ({c})"),
                            None => "Finished".into(),
                        });
                    }
                }
            }
            handle.send(Event::RefreshSnapshot);
        }
    });
    Ok(info)
}

#[tauri::command]
async fn cancel_coding_task(state: State<'_, AppState>) -> Result<(), String> {
    spawn_cancel_acp(
        Arc::clone(&state.acp),
        Arc::clone(&state.acp_ui),
        state.handle.clone(),
    );
    Ok(())
}

/// Resolves friendly app names (e.g. `"browser"` → Chrome/Safari, `"chrome"` →
/// `"Google Chrome"`) and launches the macOS application directly without a shell.
pub(crate) fn launch_app(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 40
        || !trimmed.chars().all(|c| c.is_alphanumeric() || c == ' ')
    {
        return Err("Invalid application name".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    let resolved: String = match lower.as_str() {
        "browser" | "web browser" => {
            if std::path::Path::new("/Applications/Google Chrome.app").exists() {
                "Google Chrome".into()
            } else {
                "Safari".into()
            }
        }
        "chrome" | "google chrome" => "Google Chrome".into(),
        "vscode" | "vs code" | "visual studio code" => "Visual Studio Code".into(),
        "settings" | "system settings" => "System Settings".into(),
        _ => trimmed.to_string(),
    };
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("open")
            .args(["-a", &resolved])
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("Could not open {resolved}"));
        }
    }
    Ok(resolved)
}

/// On multi-monitor setups, checks where `app_name` is actually visible (polling
/// briefly for newly launched apps) and switches GemDive's active display if the
/// app lives on a different monitor than the currently shared one.
pub(crate) fn follow_app_display(
    app: &AppHandle,
    app_name: &str,
    attempts: usize,
    delay_ms: u64,
) -> Option<gemdive_capture::DisplayInfo> {
    let displays = gemdive_capture::list_displays();
    if displays.len() <= 1 {
        return None;
    }
    let rects: Vec<(u32, gemdive_core::Rect)> = displays.iter().map(|d| (d.id, d.bounds)).collect();
    let current = app
        .try_state::<AppState>()
        .and_then(|s| s.live.active_display_option())
        .or_else(|| displays.iter().find(|d| d.is_main).map(|d| d.id));
    for i in 0..attempts.max(1) {
        if let Some(did) = gemdive_input::locate_app_display(app_name, &rects) {
            if current != Some(did) {
                if let Some(info) = displays.iter().find(|d| d.id == did).cloned() {
                    select_display(app, did);
                    return Some(info);
                }
            } else {
                return None;
            }
        }
        if i + 1 < attempts.max(1) && delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
    }
    None
}

#[tauri::command]
fn run_local_command(
    app: AppHandle,
    state: State<'_, AppState>,
    text: String,
) -> Result<bool, String> {
    let Some(cmd) = parse_local_command(&text) else {
        return Ok(false);
    };
    match cmd {
        LocalCommand::Interrupt(reason) => {
            state.handle.interrupt_now(reason);
            Ok(true)
        }
        LocalCommand::SetMode(mode) => {
            state.handle.send(Event::SetMode(mode));
            Ok(true)
        }
        LocalCommand::OpenApp(app_name) => {
            let opened = launch_app(&app_name)?;
            let app_bg = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let _ = follow_app_display(&app_bg, &opened, 8, 75);
            });
            Ok(true)
        }
        LocalCommand::Action {
            label,
            action,
            effect,
        } => {
            let snap = state.handle.snapshot();
            if snap.mode != Mode::Do || !snap.gate_open {
                return Err(format!(
                    "Switch to Do mode and approve a task before running “{label}”"
                ));
            }
            state.handle.send(Event::SubmitProposal {
                proposal: Proposal {
                    task_id: format!("local-{}", snap.revision),
                    revision: snap.revision,
                    epoch: snap.epoch,
                    step_id: format!("local-{}", now_ms()),
                    observation_id: "local".into(),
                    label: label.clone(),
                    target: None,
                    action,
                    effect,
                    expected_result: label,
                },
                now_ms: now_ms(),
                target_context: "Local command".into(),
            });
            Ok(true)
        }
    }
}

#[tauri::command]
fn get_usage_totals(state: State<'_, AppState>) -> Result<UsageTotals, String> {
    state.memory.usage_totals().map_err(|e| e.to_string())
}

#[tauri::command]
fn clear_memory(state: State<'_, AppState>) -> Result<(), String> {
    state.memory.clear_all().map_err(|e| e.to_string())
}

#[tauri::command]
fn dev_set_overlay_state(state: State<'_, AppState>, target_state: OverlayVisualState) -> Result<(), String> {
    if !DEV_MODE {
        return Err("dev command disabled in release builds".into());
    }
    state.handle.send(Event::SetOverlayPreview(target_state));
    Ok(())
}

#[tauri::command]
fn dev_trigger_consent_demo(state: State<'_, AppState>, kind: String) -> Result<(), String> {
    if !DEV_MODE {
        return Err("dev command disabled in release builds".into());
    }
    if !check_permissions().accessibility {
        return Err("Grant Accessibility permission first to test consent flow".into());
    }
    let effect = if kind == "pay" {
        EffectKind::Pay
    } else {
        EffectKind::Send
    };
    state.handle.send(Event::SetMode(Mode::Do));
    state.handle.send(Event::StartTask {
        brief: TaskBrief {
            task_id: "dev-consent".into(),
            revision: 1,
            goal: "Consent sheet preview".into(),
            allowed_apps: vec!["Safari".into()],
            prohibited: vec![],
            success_check: "User reviewed".into(),
        },
    });
    // Briefly schedule approval + proposal on the single-writer loop.
    let handle = state.handle.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let rev = handle.snapshot().revision;
        handle.send(Event::ApproveBrief { revision: rev });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let snap = handle.snapshot();
        handle.send(Event::SubmitProposal {
            proposal: Proposal {
                task_id: "dev-consent".into(),
                revision: snap.revision,
                epoch: snap.epoch,
                step_id: format!("dev-step-{}", now_ms()),
                observation_id: "dev-obs".into(),
                label: if effect == EffectKind::Pay {
                    "Submit payment of $1,420.00?".into()
                } else {
                    "Send reply to Northwind Labs?".into()
                },
                target: None,
                action: ActionKind::Wait { ms: 10 },
                effect,
                expected_result: if effect == EffectKind::Pay {
                    "Account: Operating •••• 4821 · Invoice INV-1042 · Northwind Labs LLC".into()
                } else {
                    "“Hi team — following up on invoice INV-1042 ($1,420), now past due.”".into()
                },
            },
            now_ms: now_ms(),
            target_context: if effect == EffectKind::Pay {
                "Target in Safari · billing.acme.example".into()
            } else {
                "Target in Mail.app (1×)".into()
            },
        });
    });
    Ok(())
}

#[tauri::command]
async fn dev_input_proof_of_life(state: State<'_, AppState>) -> Result<String, String> {
    if !DEV_MODE {
        return Err("dev command disabled in release builds".into());
    }
    let driver = state.driver.clone();
    let latch = state.handle.latch().clone();
    if !check_permissions().accessibility {
        return Err("Grant Accessibility permission first".into());
    }
    // Open a scoped temporary epoch for the triangle nudge, then immediately close.
    let epoch = latch.trip();
    if !latch.open_for_epoch(epoch) {
        return Err("Gate interrupted before start".into());
    }
    let res = tauri::async_runtime::spawn_blocking(move || {
        let out = driver.proof_of_life_nudge(epoch);
        latch.close_at(epoch + 1);
        out
    })
    .await
    .map_err(|e| e.to_string())?;

    match res {
        Ok(()) => Ok("Nudge complete (3 tagged CGEvents)".into()),
        Err(e) => Ok(format!("Stopped: {e}")),
    }
}

const DOCK_EDGE_MARGIN: f64 = 8.0;

#[derive(Clone, Copy)]
enum FloatingTier {
    /// Click-through full-screen glow/cursor layer (`NSFloatingWindowLevel` = 3).
    Overlay,
    /// Interactive floating island; strictly above `Overlay` so approvals stay clickable.
    Dock,
    /// Menu bar popover and drag helper; strictly above `Dock`.
    Popover,
    /// Explicit review/consent sheet (`NSModalPanelWindowLevel` = 8); highest in GemDive.
    Consent,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn quartz_rect_to_appkit(rect: gemdive_core::Rect, main_height: f64) -> (f64, f64, f64, f64) {
    let w = rect.width.max(1.0);
    let h = rect.height.max(1.0);
    (rect.x, main_height - (rect.y + h), w, h)
}

fn dock_origin_for_display(bounds: gemdive_core::Rect, work_top: f64, dock_w: f64) -> (f64, f64) {
    let min_x = bounds.x + DOCK_EDGE_MARGIN;
    let max_x = (bounds.x + bounds.width - dock_w - DOCK_EDGE_MARGIN).max(min_x);
    let x = (bounds.x + (bounds.width - dock_w) / 2.0).clamp(min_x, max_x);
    let y = work_top.max(bounds.y) + DOCK_TOP_GAP;
    (x, y)
}

fn clamp_dock_origin(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    bounds: gemdive_core::Rect,
) -> (f64, f64) {
    let min_x = bounds.x + DOCK_EDGE_MARGIN;
    let max_x = (bounds.x + bounds.width - w - DOCK_EDGE_MARGIN).max(min_x);
    let min_y = bounds.y;
    let max_y = (bounds.y + bounds.height - h).max(min_y);
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

fn centered_origin_for_display(bounds: gemdive_core::Rect, win_w: f64, win_h: f64) -> (f64, f64) {
    let max_x = (bounds.x + bounds.width - win_w).max(bounds.x);
    let max_y = (bounds.y + bounds.height - win_h).max(bounds.y);
    let x = (bounds.x + (bounds.width - win_w) / 2.0).clamp(bounds.x, max_x);
    let y = (bounds.y + (bounds.height - win_h) / 2.0).clamp(bounds.y, max_y);
    (x, y)
}

fn resolve_display_rect(app: &AppHandle, display_id: Option<u32>) -> Option<gemdive_core::Rect> {
    display_bounds(display_id).or_else(|| {
        let m = app.primary_monitor().ok().flatten()?;
        let s = m.scale_factor().max(1.0);
        Some(gemdive_core::Rect {
            x: m.position().x as f64 / s,
            y: m.position().y as f64 / s,
            width: m.size().width as f64 / s,
            height: m.size().height as f64 / s,
        })
    })
}

fn display_work_top(app: &AppHandle, bounds: gemdive_core::Rect) -> f64 {
    app.available_monitors()
        .unwrap_or_default()
        .into_iter()
        .find_map(|m| {
            let s = m.scale_factor().max(1.0);
            let mx = m.position().x as f64 / s;
            let my = m.position().y as f64 / s;
            if (mx - bounds.x).abs() <= 2.0 && (my - bounds.y).abs() <= 2.0 {
                let wy = m.work_area().position.y as f64 / s;
                Some(wy.max(bounds.y))
            } else {
                None
            }
        })
        .unwrap_or(bounds.y + 25.0)
}

fn window_logical_rect(win: &tauri::WebviewWindow) -> Option<gemdive_core::Rect> {
    let scale = win.scale_factor().ok()?.max(1.0);
    let pos = win.outer_position().ok()?;
    let size = win.outer_size().ok()?;
    Some(gemdive_core::Rect {
        x: pos.x as f64 / scale,
        y: pos.y as f64 / scale,
        width: size.width as f64 / scale,
        height: size.height as f64 / scale,
    })
}

/// Applies strict macOS `NSWindowLevel`, Space-joining behavior, and (for the
/// overlay) click-through mouse ignoring. Must be called on the main thread.
fn apply_floating_tier(win: &tauri::WebviewWindow, tier: FloatingTier) {
    if matches!(tier, FloatingTier::Overlay) {
        let _ = win.set_ignore_cursor_events(true);
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(raw) = win.ns_window() {
            let ns_window = raw as *mut objc2::runtime::AnyObject;
            if !ns_window.is_null() {
                let level: isize = match tier {
                    FloatingTier::Overlay => 3, // NSFloatingWindowLevel
                    FloatingTier::Dock => 4,    // NSFloatingWindowLevel + 1
                    FloatingTier::Popover => 5, // NSFloatingWindowLevel + 2
                    FloatingTier::Consent => 8, // NSModalPanelWindowLevel
                };
                // CanJoinAllSpaces (1<<0) | IgnoresCycle (1<<6) | FullScreenAuxiliary (1<<8)
                // (+ Stationary (1<<4) for the non-interactive overlay).
                let behavior: usize = (1 << 0)
                    | (1 << 6)
                    | (1 << 8)
                    | if matches!(tier, FloatingTier::Overlay) {
                        1 << 4
                    } else {
                        0
                    };
                unsafe {
                    let _: () = objc2::msg_send![ns_window, setLevel: level];
                    let _: () = objc2::msg_send![ns_window, setCollectionBehavior: behavior];
                    if matches!(tier, FloatingTier::Overlay) {
                        let _: () = objc2::msg_send![
                            ns_window,
                            setIgnoresMouseEvents: objc2::runtime::Bool::YES
                        ];
                    }
                }
            }
        }
    }
}

/// Shows a floating window without calling `makeKeyAndOrderFront:` on macOS,
/// so it appears on the active Space of its display at its assigned tier without
/// stealing keyboard focus from the user's app. Must be called on the main thread.
fn show_floating_window(win: &tauri::WebviewWindow, tier: FloatingTier) {
    apply_floating_tier(win, tier);
    #[cfg(target_os = "macos")]
    {
        if let Ok(raw) = win.ns_window() {
            let ns_window = raw as *mut objc2::runtime::AnyObject;
            if !ns_window.is_null() {
                unsafe {
                    let _: () = objc2::msg_send![ns_window, orderFrontRegardless];
                }
                return;
            }
        }
    }
    let _ = win.show();
}

/// Sets a window's frame in global Quartz logical coordinates. On macOS this
/// applies `setFrame:display:` atomically so moving between displays of
/// different heights never shifts the top-left corner via `setContentSize:`.
/// Must be called on the main thread.
fn set_window_frame_quartz(win: &tauri::WebviewWindow, rect: gemdive_core::Rect) {
    #[cfg(target_os = "macos")]
    {
        if let (Some(main), Ok(raw)) = (main_display_bounds(), win.ns_window()) {
            let ns_window = raw as *mut objc2::runtime::AnyObject;
            if !ns_window.is_null() {
                let (x, y, w, h) = quartz_rect_to_appkit(rect, main.height);
                let frame = objc2_core_foundation::CGRect::new(
                    objc2_core_foundation::CGPoint::new(x, y),
                    objc2_core_foundation::CGSize::new(w, h),
                );
                unsafe {
                    let _: () = objc2::msg_send![
                        ns_window,
                        setFrame: frame,
                        display: objc2::runtime::Bool::YES
                    ];
                }
                return;
            }
        }
    }
    let _ = win.set_size(LogicalSize::new(rect.width.max(1.0), rect.height.max(1.0)));
    let _ = win.set_position(LogicalPosition::new(rect.x, rect.y));
}

/// Keeps the floating dock on `display_id` so approvals and controls follow
/// screen switches (preserving manual placement if the dock is already on that
/// display, while clamping it away from monitor seams).
fn move_dock_to_display(app: &AppHandle, display_id: Option<u32>) {
    let Some(bounds) = resolve_display_rect(app, display_id) else {
        return;
    };
    let work_top = display_work_top(app, bounds);
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(dock) = app_handle.get_webview_window("dock") else {
            return;
        };
        let cur = window_logical_rect(&dock).unwrap_or(gemdive_core::Rect {
            x: 0.0,
            y: 0.0,
            width: DOCK_INITIAL_WIDTH,
            height: DOCK_BASE_HEIGHT,
        });
        let center = gemdive_core::Point {
            x: cur.x + cur.width / 2.0,
            y: cur.y + cur.height / 2.0,
        };
        let (target_x, target_y) = if bounds.contains(center) {
            clamp_dock_origin(cur.x, cur.y, cur.width, cur.height, bounds)
        } else {
            dock_origin_for_display(bounds, work_top, cur.width)
        };
        if (target_x - cur.x).abs() > 0.5 || (target_y - cur.y).abs() > 0.5 {
            set_window_frame_quartz(
                &dock,
                gemdive_core::Rect {
                    x: target_x,
                    y: target_y,
                    width: cur.width,
                    height: cur.height,
                },
            );
        }
        if dock.is_visible().unwrap_or(false) {
            show_floating_window(&dock, FloatingTier::Dock);
        } else {
            apply_floating_tier(&dock, FloatingTier::Dock);
        }
    });
}

/// Positions the transparent overlay window on `display_id` (or the main display)
/// using exact global Quartz logical points (`CGDisplayBounds` on macOS).
///
/// Keeping the overlay sized to a single active display avoids macOS clipping
/// a multi-display `NSWindow` when "Displays have separate Spaces" is enabled
/// and avoids mixed-DPI coordinate skew between Retina and 1× monitors.
fn sync_overlay_bounds(
    app: &AppHandle,
    overlay_origin: &Arc<Mutex<(f64, f64)>>,
    overlay_bounds: &Arc<Mutex<gemdive_core::Rect>>,
    display_id: Option<u32>,
) {
    if app.get_webview_window("overlay").is_none() {
        return;
    }
    let Some(bounds) = resolve_display_rect(app, display_id) else {
        return;
    };
    let changed = overlay_bounds
        .lock()
        .map(|mut prev| {
            let diff = (prev.x - bounds.x).abs() > 0.5
                || (prev.y - bounds.y).abs() > 0.5
                || (prev.width - bounds.width).abs() > 0.5
                || (prev.height - bounds.height).abs() > 0.5;
            if diff {
                *prev = bounds;
            }
            diff
        })
        .unwrap_or(true);
    if let Ok(mut guard) = overlay_origin.lock() {
        *guard = (bounds.x, bounds.y);
    }
    if changed {
        let app_handle = app.clone();
        let origin_ref = Arc::clone(overlay_origin);
        let _ = app.run_on_main_thread(move || {
            if let Some(overlay) = app_handle.get_webview_window("overlay") {
                set_window_frame_quartz(&overlay, bounds);
                apply_floating_tier(&overlay, FloatingTier::Overlay);
                // Read back the actual frame origin in case AppKit constrained the
                // overlay window (e.g. below a notch or menu bar) so the drawn
                // cursor stays aligned with the real OS click point.
                if let Some(actual) = window_logical_rect(&overlay) {
                    if (actual.x - bounds.x).abs() > 0.5 || (actual.y - bounds.y).abs() > 0.5 {
                        if let Ok(mut guard) = origin_ref.lock() {
                            *guard = (actual.x, actual.y);
                        }
                        let _ = app_handle.emit_to(
                            "overlay",
                            CAPTURE_RECT_EVENT,
                            CaptureRectUpdate {
                                x: bounds.x - actual.x,
                                y: bounds.y - actual.y,
                                width: bounds.width.max(1.0),
                                height: bounds.height.max(1.0),
                                origin_x: actual.x,
                                origin_y: actual.y,
                            },
                        );
                    }
                }
            }
            if let Some(dock) = app_handle.get_webview_window("dock") {
                apply_floating_tier(&dock, FloatingTier::Dock);
            }
        });
    }
    let _ = app.emit_to(
        "overlay",
        CAPTURE_RECT_EVENT,
        CaptureRectUpdate {
            x: 0.0,
            y: 0.0,
            width: bounds.width.max(1.0),
            height: bounds.height.max(1.0),
            origin_x: bounds.x,
            origin_y: bounds.y,
        },
    );
}

/// Switches the active captured display, moves the overlay and dock onto it,
/// and refreshes snapshots so the UI and capture loop update immediately.
pub(crate) fn select_display(app: &AppHandle, display_id: u32) {
    if let Some(state) = app.try_state::<AppState>() {
        state.live.set_active_display(display_id);
        sync_overlay_bounds(
            app,
            &state.overlay_origin,
            &state.overlay_bounds,
            Some(display_id),
        );
        move_dock_to_display(app, Some(display_id));
        state.handle.send(Event::RefreshSnapshot);
    }
}

/// Ensures the overlay window covers global point `pt` (fast path: single rect
/// check with zero OS calls when `pt` is already on the current overlay display).
/// Returns the overlay's global logical `(origin_x, origin_y)`.
fn ensure_overlay_covers_point(app: &AppHandle, pt: gemdive_core::Point) -> (f64, f64) {
    let Some(state) = app.try_state::<AppState>() else {
        return (0.0, 0.0);
    };
    let current = state
        .overlay_bounds
        .lock()
        .map(|g| *g)
        .unwrap_or_default();
    if current.width > 0.0 && current.height > 0.0 && current.contains(pt) {
        return (current.x, current.y);
    }
    if let Some(info) = display_containing_point(pt) {
        sync_overlay_bounds(
            app,
            &state.overlay_origin,
            &state.overlay_bounds,
            Some(info.id),
        );
        return (info.bounds.x, info.bounds.y);
    }
    state.overlay_origin.lock().map(|g| *g).unwrap_or((0.0, 0.0))
}

fn activate_and_focus(app: &AppHandle, label: &str, center: bool) {
    let app_handle = app.clone();
    let label = label.to_string();
    let _ = app.run_on_main_thread(move || {
        #[cfg(target_os = "macos")]
        {
            let _ = app_handle.show();
            unsafe {
                if let Some(cls) = objc2::runtime::AnyClass::get(c"NSApplication") {
                    let shared: *mut objc2::runtime::AnyObject =
                        objc2::msg_send![cls, sharedApplication];
                    if !shared.is_null() {
                        let _: () = objc2::msg_send![
                            shared,
                            activateIgnoringOtherApps: objc2::runtime::Bool::YES
                        ];
                    }
                }
            }
        }
        if let Some(win) = app_handle.get_webview_window(&label) {
            if center {
                let active_display = app_handle
                    .try_state::<AppState>()
                    .and_then(|s| s.live.active_display_option());
                if let (Some(b), Some(r)) = (
                    resolve_display_rect(&app_handle, active_display),
                    window_logical_rect(&win),
                ) {
                    let (x, y) = centered_origin_for_display(b, r.width, r.height);
                    let _ = win.set_position(LogicalPosition::new(x, y));
                } else {
                    let _ = win.center();
                }
            }
            let _ = win.show();
            let _ = win.set_focus();
        }
    });
}

fn build_windows(
    app: &AppHandle,
    show_onboarding: bool,
    overlay_origin: Arc<Mutex<(f64, f64)>>,
    overlay_bounds: Arc<Mutex<gemdive_core::Rect>>,
    tray_opened_at_ms: Arc<AtomicU64>,
    tray_hidden_at_ms: Arc<AtomicU64>,
) -> tauri::Result<()> {
    let (mon_x, mon_y, mon_w, _mon_h, scale) = app
        .primary_monitor()?
        .map(|m| {
            let pos = m.position();
            let size = m.size();
            (
                pos.x as f64,
                pos.y as f64,
                size.width as f64,
                size.height as f64,
                m.scale_factor(),
            )
        })
        .unwrap_or((0.0, 0.0, 1440.0, 900.0, 2.0));

    // Resident full-screen click-through overlay excluded from screen capture.
    let overlay = WebviewWindowBuilder::new(app, "overlay", WebviewUrl::App("overlay.html".into()))
        .title("GemDive Overlay")
        .transparent(true)
        .decorations(false)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .focusable(false)
        .skip_taskbar(true)
        .visible_on_all_workspaces(true)
        .content_protected(true)
        .visible(true)
        .build()?;
    apply_floating_tier(&overlay, FloatingTier::Overlay);
    let initial_display = app
        .try_state::<AppState>()
        .and_then(|s| s.live.active_display_option());
    sync_overlay_bounds(app, &overlay_origin, &overlay_bounds, initial_display);
    let app_for_overlay = app.clone();
    let origin_for_overlay = Arc::clone(&overlay_origin);
    let bounds_for_overlay = Arc::clone(&overlay_bounds);
    overlay.on_window_event(move |ev| {
        if matches!(ev, WindowEvent::ScaleFactorChanged { .. }) {
            let active = app_for_overlay
                .try_state::<AppState>()
                .and_then(|s| s.live.active_display_option());
            sync_overlay_bounds(&app_for_overlay, &origin_for_overlay, &bounds_for_overlay, active);
            let app_tier = app_for_overlay.clone();
            let _ = app_for_overlay.run_on_main_thread(move || {
                if let Some(ov) = app_tier.get_webview_window("overlay") {
                    apply_floating_tier(&ov, FloatingTier::Overlay);
                }
            });
            if let Some(st) = app_for_overlay.try_state::<AppState>() {
                st.handle.send(Event::RefreshSnapshot);
            }
        }
    });

    // Top island, centred just below the menu bar of the primary display.
    let dock_w = DOCK_INITIAL_WIDTH;
    let dock_h = DOCK_BASE_HEIGHT;
    let log_x = mon_x / scale;
    let log_w = mon_w / scale;
    let work_top = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| m.work_area().position.y as f64 / m.scale_factor())
        .unwrap_or(mon_y / scale + 25.0);
    let dock_builder = WebviewWindowBuilder::new(app, "dock", WebviewUrl::App("dock.html".into()))
        .title("GemDive")
        .inner_size(dock_w, dock_h)
        .position(log_x + (log_w - dock_w) / 2.0, work_top + DOCK_TOP_GAP)
        .transparent(true)
        .decorations(false)
        // The system shadow follows the rounded glass and lifts it off the page.
        .shadow(true)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible_on_all_workspaces(true)
        .accept_first_mouse(true)
        .content_protected(true)
        .visible(true);
    // Native frosted glass: WebKit's backdrop-filter cannot blur what is behind
    // a transparent window, so the translucency comes from AppKit instead.
    #[cfg(target_os = "macos")]
    let dock_builder = dock_builder.effects(
        EffectsBuilder::new()
            .effect(Effect::HudWindow)
            .state(EffectState::Active)
            .radius(DOCK_RADIUS)
            .build(),
    );
    let dock = dock_builder.build()?;
    let _ = dock.set_size(LogicalSize::new(dock_w, dock_h));
    apply_floating_tier(&dock, FloatingTier::Dock);
    dock.on_window_event(|event| {
        if let WindowEvent::Focused(focused) = event {
            DOCK_FOCUSED.store(*focused, Ordering::Release);
        }
    });

    // Menu bar popover (hidden until tray click; hides on blur with macOS grace window).
    let tray_h = 390.0;
    let tray_builder = WebviewWindowBuilder::new(app, "tray", WebviewUrl::App("tray.html".into()))
        .title("GemDive Menu")
        .inner_size(TRAY_WIDTH, tray_h)
        .transparent(true)
        .decorations(false)
        .shadow(true)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible_on_all_workspaces(true)
        .accept_first_mouse(true)
        .visible(false);
    #[cfg(target_os = "macos")]
    let tray_builder = tray_builder.effects(
        EffectsBuilder::new()
            .effect(Effect::Popover)
            .state(EffectState::Active)
            .radius(12.0)
            .build(),
    );
    let tray = tray_builder.build()?;
    apply_floating_tier(&tray, FloatingTier::Popover);
    let tray_ref = tray.clone();
    tray.on_window_event(move |ev| {
        if let WindowEvent::Focused(false) = ev {
            let opened_at = tray_opened_at_ms.load(Ordering::Acquire);
            if now_ms().saturating_sub(opened_at) < 400 {
                return;
            }
            if tray_ref.is_visible().unwrap_or(false) {
                tray_hidden_at_ms.store(now_ms(), Ordering::Release);
                let _ = tray_ref.hide();
            }
        }
    });

    // Isolated consent/review window (excluded from capture & automation).
    let consent = WebviewWindowBuilder::new(app, "consent", WebviewUrl::App("consent.html".into()))
        .title("GemDive · Review")
        .inner_size(460.0, 460.0)
        .center()
        .transparent(true)
        .decorations(false)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible_on_all_workspaces(true)
        .accept_first_mouse(true)
        .content_protected(true)
        .visible(false)
        .build()?;
    apply_floating_tier(&consent, FloatingTier::Consent);
    let consent_ref = consent.clone();
    let app_for_consent = app.clone();
    consent.on_window_event(move |ev| {
        if let WindowEvent::CloseRequested { api, .. } = ev {
            api.prevent_close();
            if let Some(st) = app_for_consent.try_state::<AppState>() {
                if let Some(req) = st.handle.snapshot().pending_consent {
                    st.handle.send(Event::ConsentDecision {
                        request_id: req.id,
                        approved: false,
                        channel: ApprovalChannel::Click,
                        now_ms: now_ms(),
                    });
                }
            }
            let _ = consent_ref.hide();
        }
    });

    // First-launch onboarding window (hide on close so it can always be reopened).
    let onboarding_builder = WebviewWindowBuilder::new(
        app,
        "onboarding",
        WebviewUrl::App("onboarding.html".into()),
    )
    .title("Welcome to GemDive")
    .inner_size(600.0, 670.0)
    .center()
    .resizable(false)
    .transparent(true)
    .visible(show_onboarding);
    #[cfg(target_os = "macos")]
    let onboarding_builder = onboarding_builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .effects(
            EffectsBuilder::new()
                .effect(Effect::UnderWindowBackground)
                .state(EffectState::FollowsWindowActiveState)
                .build(),
        );
    let onboarding = onboarding_builder.build()?;
    let onboard_ref = onboarding.clone();
    onboarding.on_window_event(move |ev| {
        if let WindowEvent::CloseRequested { api, .. } = ev {
            api.prevent_close();
            let _ = onboard_ref.hide();
        }
    });
    if show_onboarding {
        let _ = onboarding.set_focus();
    }

    // Floating drag-app-to-permissions helper shown beside System Settings.
    let perm_helper = WebviewWindowBuilder::new(
        app,
        "perm-helper",
        WebviewUrl::App("perm-helper.html".into()),
    )
    .title("GemDive · Drag to Permissions")
    .inner_size(328.0, 166.0)
    .transparent(true)
    .decorations(false)
    .shadow(false)
    .resizable(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .accept_first_mouse(true)
    .visible(false)
    .build()?;
    apply_floating_tier(&perm_helper, FloatingTier::Popover);
    let helper_ref = perm_helper.clone();
    perm_helper.on_window_event(move |ev| {
        if let WindowEvent::CloseRequested { api, .. } = ev {
            api.prevent_close();
            let _ = helper_ref.hide();
        }
    });

    // Settings & Telemetry window (hide on close so it can always be reopened).
    // Sized to fit all core General and Voice & AI controls without scrolling,
    // clamped to the primary monitor's usable work area on smaller displays.
    let (settings_w, settings_h) = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| {
            let s = m.scale_factor().max(1.0);
            let wa = m.work_area().size;
            (
                (wa.width as f64 / s - 48.0).clamp(640.0, 760.0),
                (wa.height as f64 / s - 48.0).clamp(560.0, 780.0),
            )
        })
        .unwrap_or((760.0, 780.0));
    let settings_win =
        WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("settings.html".into()))
            .title("GemDive · Settings & Telemetry")
            .inner_size(settings_w, settings_h)
            .min_inner_size(640.0, 560.0)
            .center()
            .resizable(true)
            .visible(false)
            .build()?;
    let settings_ref = settings_win.clone();
    settings_win.on_window_event(move |ev| {
        if let WindowEvent::CloseRequested { api, .. } = ev {
            api.prevent_close();
            let _ = settings_ref.hide();
        }
    });

    Ok(())
}

fn setup_tray(
    app: &AppHandle,
    tray_opened_at_ms: Arc<AtomicU64>,
    tray_hidden_at_ms: Arc<AtomicU64>,
) -> tauri::Result<()> {
    let icon = Image::from_bytes(include_bytes!("../icons/tray-template.png"))?;
    #[cfg(target_os = "macos")]
    let builder = TrayIconBuilder::with_id("gemdive-tray").icon_templated(icon);
    #[cfg(not(target_os = "macos"))]
    let builder = TrayIconBuilder::with_id("gemdive-tray").icon(icon);

    builder
        .tooltip("GemDive")
        .on_tray_icon_event(move |tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                ..
            } = event
            {
                let app = tray.app_handle();
                if let Some(win) = app.get_webview_window("tray") {
                    if win.is_visible().unwrap_or(false) {
                        tray_hidden_at_ms.store(now_ms(), Ordering::Release);
                        let _ = win.hide();
                    } else if now_ms().saturating_sub(tray_hidden_at_ms.load(Ordering::Acquire))
                        >= 300
                    {
                        let scale = win.scale_factor().unwrap_or(2.0);
                        let (rx, ry, rw, rh) = match (rect.position, rect.size) {
                            (tauri::Position::Physical(p), tauri::Size::Physical(s)) => (
                                p.x as f64 / scale,
                                p.y as f64 / scale,
                                s.width as f64 / scale,
                                s.height as f64 / scale,
                            ),
                            (tauri::Position::Logical(p), tauri::Size::Logical(s)) => {
                                (p.x, p.y, s.width, s.height)
                            }
                            (tauri::Position::Physical(p), tauri::Size::Logical(s)) => {
                                (p.x as f64 / scale, p.y as f64 / scale, s.width, s.height)
                            }
                            (tauri::Position::Logical(p), tauri::Size::Physical(s)) => {
                                (p.x, p.y, s.width as f64 / scale, s.height as f64 / scale)
                            }
                        };
                        let (mon_x, mon_w, mon_h) = app
                            .available_monitors()
                            .unwrap_or_default()
                            .into_iter()
                            .find_map(|m| {
                                let s = m.scale_factor().max(1.0);
                                let p = m.position();
                                let sz = m.size();
                                let mx = p.x as f64 / s;
                                let mw = sz.width as f64 / s;
                                let wa_h = m.work_area().size.height as f64 / s;
                                if rx >= mx && rx <= mx + mw {
                                    Some((mx, mw, wa_h))
                                } else {
                                    None
                                }
                            })
                            .unwrap_or((0.0, 1440.0, 900.0));
                        let max_h = (mon_h - 24.0).max(200.0);
                        if let Ok(sz) = win.outer_size() {
                            let cur_h = sz.height as f64 / scale;
                            if cur_h > max_h {
                                let _ = win.set_size(LogicalSize::new(TRAY_WIDTH, max_h));
                            }
                        }
                        let x = (rx + rw / 2.0 - TRAY_WIDTH / 2.0)
                            .clamp(mon_x + 4.0, (mon_x + mon_w - TRAY_WIDTH - 4.0).max(mon_x + 4.0));
                        let y = ry + rh + 4.0;
                        tray_opened_at_ms.store(now_ms(), Ordering::Release);
                        let _ = win.set_position(LogicalPosition::new(x, y));
                        activate_and_focus(app, "tray", false);
                    }
                }
            }
        })
        .build(app)?;
    Ok(())
}

fn install_panic_hook() {
    thread_local! {
        static IN_PANIC_HOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let already_in_hook = IN_PANIC_HOOK.with(|flag| flag.replace(true));
        if !already_in_hook {
            let log_dir = PANIC_TELEMETRY
                .get()
                .and_then(|t| t.log_dir())
                .unwrap_or_else(telemetry::default_app_log_dir);
            let path = log_dir.join("crash.log");
            let prev_path = log_dir.join("crash.prev.log");
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            telemetry::rotate_file_if_large(&path, &prev_path);
            let thread = std::thread::current();
            let name = thread.name().unwrap_or("<unnamed>");
            let scrubbed_info = telemetry::scrub_multiline(&info.to_string());
            let scrubbed_bt =
                telemetry::scrub_multiline(&std::backtrace::Backtrace::force_capture().to_string());
            let summary = format!("thread={name}: {scrubbed_info}");
            let flight_recorder = PANIC_TELEMETRY
                .get()
                .map(|t| t.try_capture_panic_flight_recorder(&summary, 40));
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                use std::io::Write;
                let _ = writeln!(
                    file,
                    "\n=== PANIC at ms={} version={} thread={name} ===\n{scrubbed_info}\n{scrubbed_bt}",
                    now_ms(),
                    env!("CARGO_PKG_VERSION")
                );
                if let Some(fr) = flight_recorder {
                    let _ = write!(file, "{fr}");
                }
            }
            IN_PANIC_HOOK.with(|flag| flag.set(false));
        }
        prev(info);
    }));
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    install_panic_hook();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "gemdive=info,gemdive_core=info,gemdive_input=info".into()),
        )
        .init();

    tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let memory = app
                .path()
                .app_data_dir()
                .ok()
                .and_then(|dir| MemoryStore::open(dir.join("gemdive.db")).ok())
                .unwrap_or_else(|| {
                    warn!("falling back to in-memory SQLite store");
                    MemoryStore::open_in_memory().expect("in-memory sqlite")
                });

            let initial_settings = AppSettings::load(&memory);
            let log_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| telemetry::default_app_log_dir());
            let telemetry = Arc::new(TelemetryLog::with_storage(
                log_dir,
                env!("CARGO_PKG_VERSION"),
                initial_settings.persist_telemetry,
            ));
            let _ = PANIC_TELEMETRY.set(Arc::clone(&telemetry));
            let settings = Arc::new(Mutex::new(initial_settings.clone()));
            let hold_mode = Arc::new(AtomicBool::new(
                initial_settings.hotkey_mode == HotkeyMode::Hold,
            ));
            let hotkey_status = Arc::new(Mutex::new("Registering…".to_string()));
            let hide_dock_gen = Arc::new(AtomicU64::new(0));
            let dock_pinned = Arc::new(AtomicBool::new(false));
            let pending_update = Arc::new(Mutex::new(None));

            let latch = StopLatch::new();
            let driver = InputDriver::new(latch.clone());
            let live =
                LiveRuntime::new(app.handle().clone(), memory.clone(), Arc::clone(&telemetry));
            live.transmit.store(
                initial_settings.hotkey_mode != HotkeyMode::Push,
                Ordering::Release,
            );
            live.set_audio_output(
                initial_settings.voice_enabled,
                initial_settings.voice_volume,
            );
            live.set_voice_prefs(initial_settings.to_voice_prefs());
            let last_approved_ms = Arc::new(AtomicU64::new(0));
            let handler = Arc::new(ShellHandler {
                app: app.handle().clone(),
                driver: driver.clone(),
                live: live.clone(),
                last_approved_ms: Arc::clone(&last_approved_ms),
                was_gate_open: AtomicBool::new(false),
                was_review_ready: AtomicBool::new(false),
                was_do_mode: AtomicBool::new(false),
            });
            let rt = tauri::async_runtime::handle();
            let handle = TaskController::spawn_on(rt.inner(), DEV_MODE, latch, handler);

            let perms = check_permissions();
            handle.send(Event::UpdatePermissions(perms));
            let acp = Arc::new(tokio::sync::Mutex::new(None));
            let acp_ui = Arc::new(Mutex::new(AcpUiState::default()));
            let monitor = try_start_monitor(
                app.handle(),
                &handle,
                &live,
                &telemetry,
                &hold_mode,
                &acp,
                &acp_ui,
            );
            let cap_handle = handle.clone();
            let cap_display = live.active_display_id();
            let cap_connected = live.is_connected_flag();
            let capture_worker = CaptureWorker::start_for_display(
                live.frames(),
                350,
                move || {
                    if !cap_connected.load(Ordering::Acquire) {
                        return false;
                    }
                    let s = cap_handle.snapshot();
                    !s.standby
                        && matches!(s.mode, Mode::Watch | Mode::Do)
                        && s.permissions.screen_recording
                        && !is_secure_event_input_enabled()
                },
                move || match cap_display.load(Ordering::Acquire) {
                    0 => None,
                    id => Some(id),
                },
            );

            let dismissed = memory.get_setting("onboarding_dismissed").as_deref() == Some("1");
            let has_key = keychain::has_api_key();
            let acp_available = is_agy_installed();
            let overlay_origin = Arc::new(Mutex::new((0.0, 0.0)));
            let overlay_bounds = Arc::new(Mutex::new(gemdive_core::Rect::default()));
            register_configured_shortcut(
                app.handle(),
                &initial_settings.hotkey_shortcut,
                Arc::clone(&hold_mode),
                handle.clone(),
                Arc::clone(&telemetry),
                &hotkey_status,
            );

            let mcp = gemdive_mcp::McpHub::new();
            let mcp_boot = mcp.clone();
            tauri::async_runtime::spawn(async move {
                let n = mcp_boot.load_default().await;
                if n > 0 {
                    info!(servers = n, "connected configured MCP servers");
                }
            });

            app.manage(AppState {
                working: Mutex::default(),
                handle: handle.clone(),
                driver,
                live,
                memory,
                telemetry,
                settings: Arc::clone(&settings),
                hold_mode,
                hotkey_status,
                hide_dock_gen: Arc::clone(&hide_dock_gen),
                dock_pinned: Arc::clone(&dock_pinned),
                pending_update: Arc::clone(&pending_update),
                monitor: Mutex::new(monitor),
                _capture_worker: capture_worker,
                acp,
                acp_ui,
                acp_available,
                last_approved_ms,
                overlay_origin: Arc::clone(&overlay_origin),
                overlay_bounds: Arc::clone(&overlay_bounds),
                mcp,
                step_outputs: Arc::new(Mutex::new(std::collections::HashMap::new())),
                ui_elements: Arc::new(Mutex::new(Vec::new())),
            });

            let needs_onboarding = !has_key
                || (!dismissed
                    && (!perms.accessibility || !perms.screen_recording || !perms.microphone));
            let tray_opened_at_ms = Arc::new(AtomicU64::new(0));
            let tray_hidden_at_ms = Arc::new(AtomicU64::new(0));
            build_windows(
                app.handle(),
                needs_onboarding,
                overlay_origin,
                overlay_bounds,
                Arc::clone(&tray_opened_at_ms),
                Arc::clone(&tray_hidden_at_ms),
            )?;
            apply_content_protection(app.handle(), initial_settings.allow_screenshots);

            // In Watch mode, gently trail the user's real pointer so Gem's
            // overlay cursor visibly follows along. Sleeps completely otherwise.
            let follow_app = app.handle().clone();
            let mut follow_snaps = handle.subscribe();
            tauri::async_runtime::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(40));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    if follow_snaps
                        .wait_for(|s| !s.standby && s.mode == Mode::Watch && s.overlay.cursor_visible)
                        .await
                        .is_err()
                    {
                        break;
                    }
                    let mut last: Option<(f64, f64)> = None;
                    let mut last_display: Option<u32> = None;
                    loop {
                        let (active, reviewing) = {
                            let s = follow_snaps.borrow();
                            (
                                !s.standby && s.mode == Mode::Watch && s.overlay.cursor_visible,
                                s.phase == TaskPhase::Ready || s.pending_consent.is_some(),
                            )
                        };
                        if !active {
                            break;
                        }
                        if let Some(pt) = current_cursor_location() {
                            let moved = last.is_none_or(|(lx, ly)| {
                                (pt.x - lx).hypot(pt.y - ly) > 1.0
                            });
                            if moved {
                                last = Some((pt.x, pt.y));
                                // When the user enters Watch mode or crosses onto another
                                // monitor, follow them there (without yanking the overlay
                                // back if they nudge the mouse after a spoken switch_screen,
                                // or while a plan/consent approval prompt is awaiting a click).
                                let mut on_active_display = true;
                                if let Some(info) = display_containing_point(pt) {
                                    if !reviewing && last_display.is_some_and(|prev| prev != info.id)
                                    {
                                        select_display(&follow_app, info.id);
                                    } else {
                                        let active_id = follow_app
                                            .try_state::<AppState>()
                                            .and_then(|s| s.live.active_display_option());
                                        on_active_display = match active_id {
                                            Some(id) => id == info.id,
                                            None => info.is_main,
                                        };
                                    }
                                    last_display = Some(info.id);
                                }
                                if on_active_display {
                                    let (ox, oy) = follow_app
                                        .try_state::<AppState>()
                                        .and_then(|s| s.overlay_origin.lock().ok().map(|g| *g))
                                        .unwrap_or((0.0, 0.0));
                                    let _ = follow_app.emit_to(
                                        "overlay",
                                        CURSOR_EVENT,
                                        CursorUpdate {
                                            x: pt.x + 14.0,
                                            y: pt.y + 14.0,
                                            gliding: false,
                                            following: true,
                                            origin_x: ox,
                                            origin_y: oy,
                                        },
                                    );
                                }
                            }
                        }
                        tokio::select! {
                            _ = tick.tick() => {}
                            res = follow_snaps.changed() => {
                                if res.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
            });
            setup_tray(app.handle(), tray_opened_at_ms, tray_hidden_at_ms)?;
            handle.send(Event::RefreshSnapshot);

            // Silent background update check shortly after launch (release builds).
            if !DEV_MODE {
                let upd_app = app.handle().clone();
                let upd_slot = Arc::clone(&pending_update);
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(8)).await;
                    if let Ok(Some(info)) = run_update_check(&upd_app, &upd_slot).await {
                        info!(version = %info.version, "GemDive update available");
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            set_mode,
            toggle_standby,
            pause_run,
            stop_run,
            approve_brief,
            set_dock_size,
            set_tray_height,
            overlay_capture_rect,
            resume_run,
            decide_consent,
            refresh_permissions,
            request_accessibility,
            request_screen_recording,
            request_microphone,
            open_privacy_settings,
            show_permission_helper,
            hide_permission_helper,
            start_app_drag,
            reveal_app_in_finder,
            open_external_url,
            open_onboarding,
            hide_onboarding,
            get_settings,
            update_settings,
            get_hotkey_status,
            test_audio_output,
            test_live_voice,
            get_telemetry,
            clear_telemetry,
            get_diagnostics_status,
            export_diagnostics_bundle,
            reveal_diagnostics_folder,
            open_settings,
            set_dock_pinned,
            dismiss_dock,
            get_app_version,
            get_pending_update,
            check_for_update,
            install_update,
            quit_app,
            connect_live,
            disconnect_live,
            send_typed_turn,
            has_api_key,
            api_key_status,
            verify_api_key,
            save_api_key,
            delete_api_key,
            select_target_with_decision2,
            ocr_screen_region,
            escalate_hydrogen,
            acp_status,
            list_mcp_servers,
            reload_mcp_servers,
            list_skills,
            delete_skill,
            list_memories,
            delete_memory,
            delegate_coding_task,
            cancel_coding_task,
            run_local_command,
            get_usage_totals,
            clear_memory,
            dev_set_overlay_state,
            dev_trigger_consent_demo,
            dev_input_proof_of_life,
        ])
        .build(tauri::generate_context!())
        .expect("error while building GemDive")
        .run(|app_handle, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(state) = app_handle.try_state::<AppState>() {
                    state.telemetry.mark_clean_exit();
                }
            }
        });
}

#[cfg(test)]
mod verification_tests {
    use super::*;

    #[test]
    fn fast_gestures_skip_blocking_capture_while_clicks_and_consent_verify() {
        let at = gemdive_core::Point::default();
        let make = |action: ActionKind, effect: EffectKind, target: Option<gemdive_core::Rect>| {
            Proposal {
                task_id: "t".into(),
                revision: 1,
                epoch: 1,
                step_id: "s".into(),
                observation_id: "o".into(),
                label: "step".into(),
                target,
                action,
                effect,
                expected_result: "ok".into(),
            }
        };
        let click = make(ActionKind::Click { at }, EffectKind::Navigate, None);
        assert!(needs_sync_post_capture(&click));
        assert!(!needs_strict_verification(&click));

        let send_click = make(ActionKind::Click { at }, EffectKind::Send, None);
        assert!(needs_sync_post_capture(&send_click));
        assert!(needs_strict_verification(&send_click));

        let key = make(
            ActionKind::KeyChord { key: "up".into(), modifiers: vec![] },
            EffectKind::Navigate,
            None,
        );
        assert!(!needs_sync_post_capture(&key));
        assert!(!needs_strict_verification(&key));

        let scroll = make(ActionKind::Scroll { dx: 0, dy: -200, at: None }, EffectKind::Navigate, None);
        assert!(!needs_sync_post_capture(&scroll));
        assert!(!needs_strict_verification(&scroll));

        let typing = make(ActionKind::TypeText { text: "hi".into() }, EffectKind::Edit, None);
        assert!(!needs_sync_post_capture(&typing));
        assert!(!needs_strict_verification(&typing));
    }

    #[test]
    fn quartz_to_appkit_converts_secondary_display_frames() {
        let r = |x, y, width, height| gemdive_core::Rect { x, y, width, height };
        assert_eq!(quartz_rect_to_appkit(r(0.0, 0.0, 1440.0, 900.0), 900.0), (0.0, 0.0, 1440.0, 900.0));
        assert_eq!(quartz_rect_to_appkit(r(1440.0, 0.0, 1920.0, 1080.0), 900.0), (1440.0, -180.0, 1920.0, 1080.0));
        assert_eq!(quartz_rect_to_appkit(r(1440.0, -180.0, 1920.0, 1080.0), 900.0), (1440.0, 0.0, 1920.0, 1080.0));
        assert_eq!(quartz_rect_to_appkit(r(-2560.0, 0.0, 2560.0, 1440.0), 900.0), (-2560.0, -540.0, 2560.0, 1440.0));
        assert_eq!(quartz_rect_to_appkit(r(0.0, -1080.0, 1920.0, 1080.0), 900.0), (0.0, 900.0, 1920.0, 1080.0));
    }

    #[test]
    fn dock_and_consent_stay_centered_and_clamped_on_secondary_displays() {
        let right = gemdive_core::Rect { x: 1440.0, y: 0.0, width: 1920.0, height: 1080.0 };
        assert_eq!(dock_origin_for_display(right, 25.0, 420.0), (2190.0, 25.0 + DOCK_TOP_GAP));
        // Expanding near the seam clamps inside the right display instead of straddling display 1.
        assert_eq!(clamp_dock_origin(1400.0, 31.0, 600.0, 280.0, right), (1440.0 + DOCK_EDGE_MARGIN, 31.0));
        assert_eq!(clamp_dock_origin(2900.0, 31.0, 600.0, 280.0, right), (3360.0 - 600.0 - DOCK_EDGE_MARGIN, 31.0));

        let left = gemdive_core::Rect { x: -1280.0, y: 120.0, width: 1280.0, height: 720.0 };
        assert_eq!(centered_origin_for_display(left, 460.0, 460.0), (-870.0, 250.0));
        assert_eq!(dock_origin_for_display(left, 145.0, 420.0), (-850.0, 145.0 + DOCK_TOP_GAP));
    }
}
