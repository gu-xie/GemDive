use serde::{Deserialize, Serialize};

/// Three explicit assistant operating modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Voice only; screen sharing and input disabled.
    #[default]
    Talk,
    /// Voice + up to 1 FPS screen sharing; input disabled.
    Watch,
    /// Voice + screen + mouse/keyboard actuation (when gate is open).
    Do,
}

/// Lifecycle phase of the active task run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TaskPhase {
    #[default]
    Idle,
    Draft,
    Clarify,
    Ready,
    Running,
    Paused,
    Stopped,
    Verified,
}

/// Risk classification for a proposed desktop action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EffectKind {
    Read,
    Navigate,
    Edit,
    Send,
    Confirm,
    Pay,
    Delete,
}

impl EffectKind {
    /// Whether this effect must pass through the isolated consent window.
    pub fn requires_consent(self) -> bool {
        matches!(self, Self::Send | Self::Confirm | Self::Pay | Self::Delete)
    }

    /// Whether the user may approve this effect using the given channel.
    /// Payments and deletions require a physical click or key — never voice.
    pub fn can_approve_via(self, channel: ApprovalChannel) -> bool {
        match self {
            Self::Confirm | Self::Pay | Self::Delete => matches!(channel, ApprovalChannel::Click | ApprovalChannel::Key),
            Self::Send => true,
            Self::Read | Self::Navigate | Self::Edit => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalChannel {
    Click,
    Key,
    Voice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptReason {
    Escape,
    StopButton,
    StopPhrase,
    PhysicalMouse,
    PhysicalKey,
    PauseButton,
    TargetShifted,
    VerificationFailed,
    PermissionLost,
    FocusLost,
}

impl InterruptReason {
    /// Hard stops end the run and revoke its grant; soft interrupts pause and
    /// require an explicit resume.
    pub fn is_hard_stop(self) -> bool {
        matches!(self, Self::Escape | Self::StopButton | Self::StopPhrase)
    }

    pub fn pill_label(self) -> &'static str {
        match self {
            Self::PhysicalMouse => "Paused · Your mouse",
            Self::PhysicalKey => "Paused · Your keyboard",
            Self::VerificationFailed => "Paused · Check the action result",
            Self::TargetShifted => "Paused · Target moved",
            Self::PermissionLost => "Paused · Permission lost",
            Self::FocusLost => "Paused · Focus changed",
            Self::PauseButton => "Paused · Your control",
            Self::Escape | Self::StopButton | Self::StopPhrase => "Stopped",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn center(self) -> Point {
        Point {
            x: self.x + self.width / 2.0,
            y: self.y + self.height / 2.0,
        }
    }

    pub fn contains(self, pt: Point) -> bool {
        pt.x >= self.x
            && pt.x < self.x + self.width
            && pt.y >= self.y
            && pt.y < self.y + self.height
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionKind {
    Move { to: Point },
    Click { at: Point },
    DoubleClick { at: Point },
    Scroll {
        dx: i32,
        dy: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<Point>,
    },
    TypeText { text: String },
    KeyChord {
        key: String,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Wait { ms: u64 },
    /// Open an `http://` or `https://` URL directly in the default browser.
    OpenUrl { url: String },
    /// Launch or focus a local application by name.
    OpenApp { name: String },
    /// Write plain text directly to the system clipboard.
    ClipboardWrite { text: String },
    /// Execute a bounded shell/workspace command under the risk classifier.
    RunCommand {
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// Invoke a tool exposed by a connected MCP (Model Context Protocol) server.
    InvokeTool {
        server: String,
        tool: String,
        #[serde(default)]
        arguments: serde_json::Value,
    },
}

/// Stamped action proposal bound to the task revision and cancellation epoch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    pub task_id: String,
    pub revision: u64,
    pub epoch: u64,
    pub step_id: String,
    pub observation_id: String,
    pub label: String,
    pub target: Option<Rect>,
    pub action: ActionKind,
    pub effect: EffectKind,
    pub expected_result: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsentRequest {
    pub id: String,
    pub proposal: Proposal,
    pub target_context: String,
    pub summary: String,
    pub expires_at_ms: u64,
    pub voice_allowed: bool,
    #[serde(default)]
    pub crop_data_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBrief {
    pub task_id: String,
    pub revision: u64,
    pub goal: String,
    pub allowed_apps: Vec<String>,
    pub prohibited: Vec<String>,
    pub success_check: String,
}

impl TaskBrief {
    pub fn allows_app(&self, name: &str) -> bool {
        self.allowed_apps.is_empty()
            || self
                .allowed_apps
                .iter()
                .any(|app| app.trim().eq_ignore_ascii_case(name.trim()))
    }

    pub fn covers(&self, next: &Self) -> bool {
        (self.allowed_apps.is_empty() || !next.allowed_apps.is_empty())
            && next.allowed_apps.iter().all(|app| self.allows_app(app))
            && self
                .prohibited
                .iter()
                .all(|rule| next.prohibited.contains(rule))
    }
}

/// Six visual states defined in `docs/brand-mockups.html`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OverlayVisualState {
    #[default]
    Idle,
    Listening,
    Watching,
    Preview,
    Typing,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PillTone {
    #[default]
    Cobalt,
    Glacier,
    Paused,
}

/// Indexed semantic UI control rendered as a Set-of-Mark badge on the overlay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementMarker {
    pub id: usize,
    pub label: String,
    pub rect: Rect,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayState {
    pub visual: OverlayVisualState,
    /// Whether the faceted GemDive cursor arrow is drawn. Hidden during idle,
    /// listening, and physical takeover so it never competes with the user's pointer.
    pub cursor_visible: bool,
    pub x: f64,
    pub y: f64,
    /// Logical origin of the overlay window (subtracted by `overlay.ts` so
    /// global display coordinates map correctly across left/top monitors).
    #[serde(default)]
    pub origin_x: f64,
    #[serde(default)]
    pub origin_y: f64,
    pub pill: Option<String>,
    pub pill_tone: PillTone,
    pub target_ring: Option<Rect>,
    pub typing_caret: Option<Point>,
    #[serde(default)]
    pub element_markers: Vec<ElementMarker>,
}

impl Default for OverlayState {
    fn default() -> Self {
        Self {
            visual: OverlayVisualState::Idle,
            cursor_visible: false,
            x: 0.0,
            y: 0.0,
            origin_x: 0.0,
            origin_y: 0.0,
            pill: None,
            pill_tone: PillTone::Cobalt,
            target_ring: None,
            typing_caret: None,
            element_markers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineStatus {
    Ready,
    Active,
    Standby,
    Linked,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineCard {
    pub id: String,
    pub name: String,
    pub status: EngineStatus,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PermissionsState {
    pub accessibility: bool,
    pub screen_recording: bool,
    pub microphone: bool,
}

/// Immutable UI snapshot published to Tauri webviews over the narrow IPC bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSnapshot {
    #[serde(skip)]
    pub acknowledged: Vec<String>,
    #[serde(skip)]
    pub failed_steps: Vec<String>,
    #[serde(skip)]
    pub cancelled_steps: Vec<String>,
    #[serde(skip)]
    pub last_step_error: Option<String>,
    #[serde(skip)]
    pub executing: bool,
    pub mode: Mode,
    pub phase: TaskPhase,
    pub standby: bool,
    pub epoch: u64,
    pub revision: u64,
    pub gate_open: bool,
    pub status_title: String,
    pub status_subtitle: String,
    pub last_interrupt: Option<InterruptReason>,
    pub overlay: OverlayState,
    pub pending_consent: Option<ConsentRequest>,
    pub permissions: PermissionsState,
    pub engines: Vec<EngineCard>,
    pub completed_steps: usize,
    #[serde(default)]
    pub queued_steps: usize,
    pub dev_mode: bool,
    pub active_brief: Option<TaskBrief>,
    pub session_approved: bool,
    pub transcript: Option<String>,
    pub live_connected: bool,
    pub live_connecting: bool,
    pub live_model: Option<String>,
    pub live_error: Option<String>,
    pub api_key_configured: bool,
    pub acp_running: bool,
    pub acp_status_text: Option<String>,
}
