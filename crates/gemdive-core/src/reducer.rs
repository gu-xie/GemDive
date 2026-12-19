use gemdive_executor::{Scheduler, Status};
use std::collections::HashSet;

use crate::state::{
    ActionKind, ApprovalChannel, ConsentRequest, ElementMarker, EngineCard, EngineStatus,
    InterruptReason, Mode, OverlayState, OverlayVisualState, PermissionsState, PillTone, Point,
    Proposal, Rect, TaskBrief, TaskPhase, TaskSnapshot,
};

/// Default consent expiry window (60 seconds).
pub const CONSENT_TTL_MS: u64 = 60_000;

/// Events delivered to the pure task reducer.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    SetMode(Mode),
    ToggleStandby,
    BeginHold,
    EndHold,
    Wake,
    EnterStandby,
    StartTask {
        brief: TaskBrief,
    },
    ReviseTask {
        brief: TaskBrief,
    },
    ApproveSession {
        revision: u64,
    },
    ApproveBrief {
        revision: u64,
    },
    PreviewTarget {
        epoch: u64,
        revision: u64,
        label: String,
        rect: Rect,
        at: Point,
    },
    SubmitProposal {
        proposal: Proposal,
        now_ms: u64,
        target_context: String,
    },
    /// Atomically validates (1..=8 steps) and enqueues a multi-step batch through
    /// the single-writer reducer. Every step is fail-closed risk-classified; if a
    /// step requires consent, remaining steps stay queued until approved and are
    /// atomically discarded on denial, expiry, or interrupt.
    SubmitBatch {
        proposals: Vec<Proposal>,
        now_ms: u64,
        target_context: String,
    },
    ConsentDecision {
        request_id: String,
        approved: bool,
        channel: ApprovalChannel,
        now_ms: u64,
    },
    ActionDispatched {
        epoch: u64,
        step_id: String,
    },
    ActionChunkTyped {
        epoch: u64,
        step_id: String,
        chars_done: usize,
        total_chars: usize,
        caret: Option<Point>,
    },
    ActionVerified {
        epoch: u64,
        step_id: String,
        summary: String,
        now_ms: u64,
    },
    /// Marks a routine in-flight step as failed without pausing the task or
    /// closing the input gate, freeing the scheduler and cancelling any queued
    /// tail steps in the same batch so the caller can re-observe and recover.
    ActionFailed {
        epoch: u64,
        step_id: String,
        reason: String,
    },
    BeginVerification {
        epoch: u64,
        completed: usize,
    },
    TaskCompleted {
        epoch: u64,
    },
    Interrupt {
        reason: InterruptReason,
        /// Optional epoch already observed from the lock-free `StopLatch`.
        latch_epoch: Option<u64>,
    },
    Resume,
    ResumeAt {
        epoch: u64,
    },
    UpdatePermissions(PermissionsState),
    SetTranscript(Option<String>),
    /// Silently records the latest cursor coordinate so subsequent snapshots
    /// and pause pills stay aligned with the smoothly glided overlay cursor.
    SyncCursor(Point),
    /// Publishes indexed Set-of-Mark semantic UI element badges onto the overlay.
    SetElementMarkers(Vec<ElementMarker>),
    RefreshSnapshot,
    /// Dev-only visual preview trigger for cycling the 6 mockup overlay states.
    SetOverlayPreview(OverlayVisualState),
}

/// Side effects emitted by the pure reducer for the controller to execute.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    StartLive,
    StopLive,
    CloseInputGate { epoch: u64, release_held_input: bool },
    OpenInputGate { epoch: u64 },
    DispatchAction(Proposal),
    CancelInFlight { epoch: u64, flush_audio: bool },
    ShowConsent(ConsentRequest),
    DismissConsent,
    PublishSnapshot,
}

/// Single-writer state for the pure GemDive task reducer.
#[derive(Debug, Clone)]
pub struct TaskEngine {
    pub mode: Mode,
    pub phase: TaskPhase,
    pub standby: bool,
    pub epoch: u64,
    pub revision: u64,
    pub gate_open: bool,
    pub brief: Option<TaskBrief>,
    pub last_interrupt: Option<InterruptReason>,
    pub overlay: OverlayState,
    pub pending_consent: Option<ConsentRequest>,
    pub permissions: PermissionsState,
    pub completed_steps: usize,
    pub last_step_error: Option<String>,
    pub status_override: Option<(String, String)>,
    pub transcript: Option<String>,
    pub dev_mode: bool,
    pub scheduler: Scheduler<Event>,
    seen_step_ids: HashSet<String>,
    consent_seq: u64,
    hold_started_session: bool,
    session_scope: Option<TaskBrief>,
}

impl Default for TaskEngine {
    fn default() -> Self {
        Self::new(false)
    }
}

impl TaskEngine {
    /// Always initializes paused/idle with the input gate closed and zero grants.
    pub fn new(dev_mode: bool) -> Self {
        Self {
            mode: Mode::Talk,
            phase: TaskPhase::Idle,
            standby: true,
            epoch: 1,
            revision: 0,
            gate_open: false,
            brief: None,
            last_interrupt: None,
            overlay: OverlayState::default(),
            pending_consent: None,
            permissions: PermissionsState::default(),
            completed_steps: 0,
            last_step_error: None,
            status_override: None,
            transcript: None,
            dev_mode,
            scheduler: Scheduler::default(),
            seen_step_ids: HashSet::new(),
            consent_seq: 0,
            hold_started_session: false,
            session_scope: None,
        }
    }

    fn bump_epoch(&mut self, floor: Option<u64>) -> u64 {
        self.scheduler.cancel();
        self.last_step_error = None;
        let next = self.epoch + 1;
        self.epoch = floor.map_or(next, |f| f.max(next));
        self.epoch
    }

    fn close_gate(&mut self, release_held_input: bool, cmds: &mut Vec<Command>) {
        self.gate_open = false;
        cmds.push(Command::CloseInputGate {
            epoch: self.epoch,
            release_held_input,
        });
    }

    pub fn snapshot(&self) -> TaskSnapshot {
        let (status_title, status_subtitle) = self.status_override.clone().unwrap_or_else(|| {
            if self.standby {
                (
                    "Standby · ⌃ Space".to_string(),
                    "Press ⌃ Space to talk or choose a mode".to_string(),
                )
            } else {
                match (self.mode, self.phase) {
                    (_, TaskPhase::Paused) => (
                        "Paused · Interrupted".to_string(),
                        "Say “Gem, resume” or choose Resume".to_string(),
                    ),
                    (_, TaskPhase::Stopped) => (
                        "Stopped".to_string(),
                        "Run revoked — start a new task when ready".to_string(),
                    ),
                    (_, TaskPhase::Verified) => (
                        "Verified".to_string(),
                        "Done — control returned to you".to_string(),
                    ),
                    (Mode::Talk, _) => (
                        "Talk · Listening".to_string(),
                        "Voice only — screen sharing and input are off".to_string(),
                    ),
                    (Mode::Watch, _) => (
                        "Watch · Sharing screen".to_string(),
                        "1 FPS observation — no clicks or keystrokes".to_string(),
                    ),
                    (Mode::Do, TaskPhase::Running) => (
                        "Do · Active".to_string(),
                        self.brief
                            .as_ref()
                            .map(|b| b.goal.clone())
                            .unwrap_or_else(|| "Ready for guarded action".to_string()),
                    ),
                    (Mode::Do, TaskPhase::Ready) => (
                        "Do · Ready".to_string(),
                        "Review the scope and approve to begin".to_string(),
                    ),
                    (Mode::Do, _) => (
                        "Do · Armed".to_string(),
                        "Waiting for a task brief and approval".to_string(),
                    ),
                }
            }
        });

        let duplex_status = if self.standby {
            EngineStatus::Standby
        } else {
            EngineStatus::Active
        };
        let duplex_detail = if self.standby {
            "Idle".to_string()
        } else if self.mode == Mode::Talk {
            "Voice".to_string()
        } else {
            "1 FPS".to_string()
        };

        TaskSnapshot {
            acknowledged: self.scheduler.acknowledgements(),
            failed_steps: self.scheduler.refused(),
            cancelled_steps: self.scheduler.cancelled(),
            last_step_error: self.last_step_error.clone(),
            executing: self.scheduler.busy(),
            mode: self.mode,
            phase: self.phase,
            standby: self.standby,
            epoch: self.epoch,
            revision: self.revision,
            gate_open: self.gate_open,
            status_title,
            status_subtitle,
            last_interrupt: self.last_interrupt,
            overlay: self.overlay.clone(),
            pending_consent: self.pending_consent.clone(),
            permissions: self.permissions,
            engines: vec![
                EngineCard {
                    id: "duplex-1".into(),
                    name: "Gemini Live 1".into(),
                    status: duplex_status,
                    detail: duplex_detail,
                },
                EngineCard {
                    id: "decision-2".into(),
                    name: "Gemini Decision 2".into(),
                    status: EngineStatus::Ready,
                    detail: "Ready".into(),
                },
                EngineCard {
                    id: "hydrogen-4".into(),
                    name: "Gemini 4 Hydrogen".into(),
                    status: EngineStatus::Standby,
                    detail: "Standby".into(),
                },
            ],
            completed_steps: self.completed_steps,
            queued_steps: self.scheduler.pending_len(),
            dev_mode: self.dev_mode,
            active_brief: self.brief.clone(),
            session_approved: self.session_scope.is_some(),
            transcript: self.transcript.clone(),
            live_connected: false,
            live_connecting: false,
            live_model: None,
            live_error: None,
            api_key_configured: false,
            acp_running: false,
            acp_status_text: None,
        }
    }
}

/// Applies one event to `engine` and returns the deterministic list of side-effect commands.
pub fn reduce(engine: &mut TaskEngine, event: Event) -> Vec<Command> {
    let mut cmds = Vec::new();
    // Preserve status_override across passive background events so warnings like
    // "Accessibility required" do not flash and disappear.
    if !matches!(
        event,
        Event::RefreshSnapshot
            | Event::UpdatePermissions(_)
            | Event::SetTranscript(_)
            | Event::SyncCursor(_)
            | Event::SetElementMarkers(_)
    ) {
        engine.status_override = None;
    }

    match event {
        Event::SetMode(mode) => {
            engine.standby = false;
            if engine.phase == TaskPhase::Stopped {
                engine.phase = TaskPhase::Idle;
            }
            let leaving_do = engine.mode == Mode::Do && mode != Mode::Do;
            if mode == Mode::Do
                && engine.mode != Mode::Do
                && engine.brief.is_some()
                && matches!(engine.phase, TaskPhase::Running | TaskPhase::Paused)
            {
                engine.phase = TaskPhase::Ready;
            }
            engine.mode = mode;

            if leaving_do {
                engine.session_scope = None;
                let epoch = engine.bump_epoch(None);
                engine.close_gate(true, &mut cmds);
                if engine.pending_consent.take().is_some() {
                    cmds.push(Command::DismissConsent);
                }
                if engine.phase == TaskPhase::Running {
                    engine.phase = TaskPhase::Paused;
                    cmds.push(Command::CancelInFlight {
                        epoch,
                        flush_audio: false,
                    });
                }
            }

            engine.overlay = match mode {
                Mode::Talk => OverlayState {
                    visual: OverlayVisualState::Listening,
                    cursor_visible: false,
                    ..OverlayState::default()
                },
                Mode::Watch => OverlayState {
                    visual: OverlayVisualState::Watching,
                    cursor_visible: true,
                    x: fallback_coord(engine.overlay.x, engine.overlay.y).0,
                    y: fallback_coord(engine.overlay.x, engine.overlay.y).1,
                    origin_x: engine.overlay.origin_x,
                    origin_y: engine.overlay.origin_y,
                    pill: Some("Watching · 1 FPS".into()),
                    pill_tone: PillTone::Glacier,
                    target_ring: None,
                    typing_caret: None,
                    element_markers: Vec::new(),
                },
                Mode::Do => OverlayState {
                    visual: if engine.phase == TaskPhase::Running {
                        OverlayVisualState::Preview
                    } else {
                        OverlayVisualState::Idle
                    },
                    cursor_visible: false,
                    ..OverlayState::default()
                },
            };
            cmds.push(Command::StartLive);
            cmds.push(Command::PublishSnapshot);
        }

        Event::BeginHold if !engine.standby => return cmds,
        Event::EndHold if !engine.hold_started_session || engine.standby => return cmds,
        Event::Wake if !engine.standby => return cmds,
        Event::EnterStandby if engine.standby => return cmds,
        Event::BeginHold
        | Event::EndHold
        | Event::Wake
        | Event::EnterStandby
        | Event::ToggleStandby => {
            engine.hold_started_session = matches!(event, Event::BeginHold);
            if engine.standby {
                engine.transcript = None;
                engine.standby = false;
                if engine.phase == TaskPhase::Stopped || engine.phase == TaskPhase::Verified {
                    engine.phase = TaskPhase::Idle;
                }
                engine.overlay = match engine.mode {
                    Mode::Talk => OverlayState {
                        visual: OverlayVisualState::Listening,
                        cursor_visible: false,
                        ..OverlayState::default()
                    },
                    Mode::Watch => OverlayState {
                        visual: OverlayVisualState::Watching,
                        cursor_visible: true,
                        x: fallback_coord(engine.overlay.x, engine.overlay.y).0,
                        y: fallback_coord(engine.overlay.x, engine.overlay.y).1,
                        origin_x: engine.overlay.origin_x,
                        origin_y: engine.overlay.origin_y,
                        pill: Some("Watching · 1 FPS".into()),
                        pill_tone: PillTone::Glacier,
                        target_ring: None,
                        typing_caret: None,
                        element_markers: Vec::new(),
                    },
                    Mode::Do => OverlayState::default(),
                };
            } else {
                engine.standby = true;
                if engine.session_scope.take().is_some() && engine.brief.is_some() {
                    engine.phase = TaskPhase::Ready;
                }
                let epoch = engine.bump_epoch(None);
                engine.close_gate(true, &mut cmds);
                if engine.pending_consent.take().is_some() {
                    cmds.push(Command::DismissConsent);
                }
                if engine.phase == TaskPhase::Running {
                    engine.phase = TaskPhase::Paused;
                }
                engine.overlay = OverlayState::default();
                cmds.push(Command::CancelInFlight {
                    epoch,
                    flush_audio: true,
                });
            }
            // Explicit connects and socket closures already own their transport.
            if matches!(
                event,
                Event::ToggleStandby | Event::BeginHold | Event::EndHold
            ) {
                cmds.push(if engine.standby {
                    Command::StopLive
                } else {
                    Command::StartLive
                });
            }
            cmds.push(Command::PublishSnapshot);
        }

        Event::StartTask { brief } | Event::ReviseTask { brief } => {
            if engine.pending_consent.is_some() || engine.phase == TaskPhase::Paused {
                return cmds;
            }
            let reuse = !engine.standby
                && engine.mode == Mode::Do
                && engine.permissions.accessibility
                && (engine.gate_open || engine.phase == TaskPhase::Verified)
                && engine
                    .session_scope
                    .as_ref()
                    .is_some_and(|scope| scope.covers(&brief));
            if !reuse {
                engine.session_scope = None;
            }
            engine.standby = false;
            engine.revision = brief.revision.max(engine.revision + 1);
            if engine.brief.as_ref().map(|b| &b.task_id) != Some(&brief.task_id) {
                engine.completed_steps = 0;
                engine.seen_step_ids.clear();
                engine.scheduler = Scheduler::default();
            }
            engine.brief = Some(TaskBrief {
                revision: engine.revision,
                ..brief
            });
            engine.phase = TaskPhase::Ready;
            engine.last_interrupt = None;
            let epoch = engine.bump_epoch(None);
            engine.close_gate(true, &mut cmds);
            cmds.push(Command::CancelInFlight {
                epoch,
                flush_audio: false,
            });
            if reuse {
                engine.phase = TaskPhase::Running;
                engine.gate_open = true;
                engine.overlay = do_active_overlay(&engine.overlay);
                cmds.push(Command::OpenInputGate { epoch });
            }
            cmds.push(Command::PublishSnapshot);
        }

        Event::ApproveBrief { revision } | Event::ApproveSession { revision } => {
            let session = matches!(event, Event::ApproveSession { .. });
            if engine.standby
                || engine.phase != TaskPhase::Ready
                || revision != engine.revision
                || engine.brief.is_none()
            {
                return cmds;
            }
            if !engine.permissions.accessibility {
                engine.status_override = Some((
                    "Accessibility required".into(),
                    "Grant Accessibility in macOS Settings to run Do mode".into(),
                ));
                cmds.push(Command::PublishSnapshot);
                return cmds;
            }
            // Approving a proposed task brief explicitly consents to running it
            // in Do mode even if the proposal arrived while in Talk or Watch mode.
            engine.mode = Mode::Do;
            engine.session_scope = if session { engine.brief.clone() } else { None };
            let epoch = engine.bump_epoch(None);
            engine.phase = TaskPhase::Running;
            engine.last_interrupt = None;
            engine.gate_open = true;
            engine.overlay = do_active_overlay(&engine.overlay);
            cmds.push(Command::OpenInputGate { epoch });
            cmds.push(Command::PublishSnapshot);
        }

        Event::PreviewTarget {
            epoch,
            revision,
            label,
            rect,
            at,
        } => {
            if epoch != engine.epoch || revision != engine.revision {
                return cmds;
            }
            if !(matches!(engine.phase, TaskPhase::Ready | TaskPhase::Running)
                || (engine.mode == Mode::Watch && !engine.standby))
            {
                return cmds;
            }
            engine.overlay = OverlayState {
                visual: OverlayVisualState::Preview,
                cursor_visible: true,
                x: at.x,
                y: at.y,
                origin_x: engine.overlay.origin_x,
                origin_y: engine.overlay.origin_y,
                pill: Some(label),
                pill_tone: PillTone::Cobalt,
                target_ring: Some(rect),
                typing_caret: None,
                element_markers: Vec::new(),
            };
            cmds.push(Command::PublishSnapshot);
        }

        Event::SubmitProposal {
            proposal,
            now_ms,
            target_context,
        } => {
            // Strict epoch, revision, phase, mode, permission, gate, and dedup checks.
            if !engine.gate_open
                || engine.phase != TaskPhase::Running
                || engine.mode != Mode::Do
                || proposal.epoch != engine.epoch
                || proposal.revision != engine.revision
                || !engine.permissions.accessibility
                || engine.seen_step_ids.contains(&proposal.step_id)
                || engine.pending_consent.is_some()
            {
                return cmds;
            }

            let mut proposal = proposal;
            proposal.effect = crate::guard::classify(&proposal);
            if engine.scheduler.busy() {
                let id = proposal.step_id.clone();
                if !engine.scheduler.defer(
                    id.clone(),
                    Event::SubmitProposal {
                        proposal,
                        now_ms,
                        target_context,
                    },
                ) {
                    engine.scheduler.record(&id, Status::Refused);
                    engine.last_step_error =
                        Some("Action queue is full; wait for active steps to finish".into());
                    cmds.push(Command::PublishSnapshot);
                }
                return cmds;
            }
            engine.seen_step_ids.insert(proposal.step_id.clone());
            engine.last_step_error = None;

            if proposal.effect.requires_consent() {
                engine.scheduler.record(&proposal.step_id, Status::Consent);
                engine.consent_seq += 1;
                let voice_allowed = proposal.effect.can_approve_via(ApprovalChannel::Voice);
                let req = ConsentRequest {
                    id: format!("consent-{}", engine.consent_seq),
                    summary: proposal.expected_result.clone(),
                    proposal,
                    target_context,
                    expires_at_ms: now_ms.saturating_add(CONSENT_TTL_MS),
                    voice_allowed,
                    crop_data_url: None,
                };
                engine.pending_consent = Some(req.clone());
                engine.overlay.cursor_visible = false;
                // Suspend the input gate (without bumping epoch) so moving the
                // mouse or pressing Tab/Enter to approve the consent sheet does
                // not trigger `TakeoverMonitor` and dismiss it.
                engine.close_gate(true, &mut cmds);
                cmds.push(Command::ShowConsent(req));
                cmds.push(Command::PublishSnapshot);
                return cmds;
            }

            apply_action_overlay(engine, &proposal);
            engine.scheduler.start(&proposal.step_id);
            cmds.push(Command::DispatchAction(proposal));
            cmds.push(Command::PublishSnapshot);
        }

        Event::SubmitBatch {
            proposals,
            now_ms,
            target_context,
        } => {
            if !engine.gate_open
                || engine.phase != TaskPhase::Running
                || engine.mode != Mode::Do
                || !engine.permissions.accessibility
                || engine.pending_consent.is_some()
                || engine.scheduler.busy()
                || engine.scheduler.pending_len() > 0
            {
                return cmds;
            }
            if crate::guard::validate_batch(&proposals, engine.epoch, engine.revision).is_err() {
                return cmds;
            }
            if proposals
                .iter()
                .any(|p| engine.seen_step_ids.contains(&p.step_id))
            {
                return cmds;
            }
            let mut iter = proposals.into_iter().map(|mut p| {
                p.effect = crate::guard::classify(&p);
                p
            });
            let Some(first) = iter.next() else {
                return cmds;
            };
            // Enqueue the tail first so even if step 0 pauses for consent, the
            // remaining steps stay bound to this epoch and cancel atomically on
            // denial, expiry, or interrupt.
            for rest in iter {
                let id = rest.step_id.clone();
                if !engine.scheduler.defer(
                    id.clone(),
                    Event::SubmitProposal {
                        proposal: rest,
                        now_ms,
                        target_context: target_context.clone(),
                    },
                ) {
                    engine.scheduler.cancel();
                    return cmds;
                }
            }
            cmds.extend(reduce(
                engine,
                Event::SubmitProposal {
                    proposal: first,
                    now_ms,
                    target_context,
                },
            ));
        }

        Event::ConsentDecision {
            request_id,
            approved,
            channel,
            now_ms,
        } => {
            let Some(req) = engine.pending_consent.clone() else {
                return cmds;
            };
            if req.id != request_id {
                return cmds;
            }

            // Voice cannot approve pay/delete. Keep the consent sheet open so the
            // user can explicitly click or press a key (or cancel).
            if approved && !req.proposal.effect.can_approve_via(channel) {
                engine.status_override = Some((
                    "Click or key required".into(),
                    "This action needs a click or key".into(),
                ));
                cmds.push(Command::PublishSnapshot);
                return cmds;
            }

            engine.pending_consent = None;
            cmds.push(Command::DismissConsent);

            let expired = now_ms > req.expires_at_ms;
            let stale = req.proposal.epoch != engine.epoch
                || req.proposal.revision != engine.revision
                || engine.phase != TaskPhase::Running
                || !engine.permissions.accessibility;

            if !approved || expired || stale {
                engine
                    .scheduler
                    .record(&req.proposal.step_id, Status::Refused);
                let epoch = engine.bump_epoch(None);
                engine.close_gate(false, &mut cmds);
                engine.phase = TaskPhase::Paused;
                engine.overlay = paused_overlay(
                    &engine.overlay,
                    if expired {
                        "Paused · Approval expired"
                    } else if !approved {
                        "Paused · Action canceled"
                    } else {
                        "Paused · State changed"
                    },
                );
                cmds.push(Command::CancelInFlight {
                    epoch,
                    flush_audio: false,
                });
                cmds.push(Command::PublishSnapshot);
                return cmds;
            }

            // Reopen the gate strictly for the approved epoch before dispatching.
            engine.last_step_error = None;
            engine.gate_open = true;
            cmds.push(Command::OpenInputGate {
                epoch: req.proposal.epoch,
            });
            apply_action_overlay(engine, &req.proposal);
            engine.scheduler.start(&req.proposal.step_id);
            cmds.push(Command::DispatchAction(req.proposal));
            cmds.push(Command::PublishSnapshot);
        }

        Event::ActionDispatched { epoch, step_id } => {
            if epoch != engine.epoch || !engine.scheduler.mark(&step_id, Status::Sent) {
                return cmds;
            }
            cmds.push(Command::PublishSnapshot);
        }

        Event::ActionChunkTyped {
            epoch,
            chars_done,
            total_chars,
            caret,
            step_id,
        } => {
            if epoch != engine.epoch || !engine.gate_open {
                return cmds;
            }
            engine.scheduler.mark(&step_id, Status::Partial);
            engine.overlay.visual = OverlayVisualState::Typing;
            engine.overlay.cursor_visible = false;
            engine.overlay.pill = Some(format!("Typing ({chars_done}/{total_chars})"));
            engine.overlay.pill_tone = PillTone::Cobalt;
            if let Some(pt) = caret {
                engine.overlay.x = pt.x;
                engine.overlay.y = pt.y;
                engine.overlay.typing_caret = Some(pt);
            }
            cmds.push(Command::PublishSnapshot);
        }

        Event::ActionVerified {
            epoch,
            step_id,
            now_ms,
            ..
        } => {
            if epoch != engine.epoch || !engine.scheduler.finish(&step_id) {
                return cmds;
            }
            engine.completed_steps += 1;
            engine.last_step_error = None;
            engine.overlay.target_ring = None;
            engine.overlay.typing_caret = None;
            engine.overlay.element_markers.clear();
            if engine.mode == Mode::Do && engine.gate_open {
                engine.overlay.cursor_visible = true;
            }
            cmds.push(Command::PublishSnapshot);
            if let Some(mut next) = engine.scheduler.next_pending() {
                // Refresh queued step timestamps so mid-batch consent sheets get a
                // full CONSENT_TTL_MS window from when they are actually presented.
                if let Event::SubmitProposal {
                    now_ms: ref mut queued_ms,
                    ..
                } = next
                {
                    *queued_ms = (*queued_ms).max(now_ms);
                }
                cmds.extend(reduce(engine, next));
            }
        }

        Event::ActionFailed {
            epoch,
            step_id,
            reason,
        } => {
            if epoch != engine.epoch || !engine.scheduler.fail(&step_id) {
                return cmds;
            }
            engine.last_step_error = Some(reason);
            engine.overlay.target_ring = None;
            engine.overlay.typing_caret = None;
            engine.overlay.element_markers.clear();
            if engine.mode == Mode::Do && engine.gate_open {
                engine.overlay.cursor_visible = true;
            }
            cmds.push(Command::PublishSnapshot);
        }

        Event::BeginVerification { epoch, completed } => {
            if epoch != engine.epoch
                || engine.phase != TaskPhase::Running
                || !engine.gate_open
                || engine.scheduler.busy()
                || engine.scheduler.pending_len() > 0
                || engine.completed_steps != completed
                || engine.pending_consent.is_some()
            {
                return cmds;
            }
            engine.close_gate(true, &mut cmds);
            engine.status_override =
                Some(("Checking result".into(), "Reading the latest screen".into()));
            cmds.push(Command::PublishSnapshot);
        }
        Event::TaskCompleted { epoch } => {
            if epoch != engine.epoch
                || engine.phase != TaskPhase::Running
                || engine.scheduler.busy()
                || engine.scheduler.pending_len() > 0
                || engine.pending_consent.is_some()
            {
                return cmds;
            }
            engine.phase = TaskPhase::Verified;
            engine.brief = None;
            engine.close_gate(false, &mut cmds);
            engine.overlay = OverlayState::default();
            cmds.push(Command::PublishSnapshot);
        }

        Event::Interrupt {
            reason,
            latch_epoch,
        } => {
            let epoch = engine.bump_epoch(latch_epoch);
            engine.last_interrupt = Some(reason);
            engine.close_gate(true, &mut cmds);
            if engine.pending_consent.take().is_some() {
                cmds.push(Command::DismissConsent);
            }

            if reason.is_hard_stop() {
                engine.session_scope = None;
                engine.standby = true;
                engine.hold_started_session = false;
                engine.brief = None;
                engine.transcript = None;
                engine.phase = TaskPhase::Stopped;
                cmds.push(Command::StopLive);
                engine.overlay = OverlayState::default();
            } else if !engine.standby
                && !matches!(
                    engine.phase,
                    TaskPhase::Ready | TaskPhase::Stopped | TaskPhase::Verified
                )
            {
                engine.phase = TaskPhase::Paused;
                engine.overlay = paused_overlay(&engine.overlay, reason.pill_label());
            }

            cmds.push(Command::CancelInFlight {
                epoch,
                flush_audio: reason.is_hard_stop() || reason == InterruptReason::PauseButton,
            });
            cmds.push(Command::PublishSnapshot);
        }

        Event::ResumeAt { epoch } if epoch != engine.epoch => return cmds,
        Event::Resume | Event::ResumeAt { .. } => {
            // Stopped runs cannot be resumed; they require a fresh brief/approval.
            if engine.standby || engine.phase != TaskPhase::Paused {
                return cmds;
            }
            if engine.brief.is_none() {
                engine.bump_epoch(None);
                engine.standby = false;
                engine.phase = TaskPhase::Idle;
                engine.last_interrupt = None;
                engine.status_override = None;
                engine.gate_open = false;
                engine.overlay = OverlayState {
                    visual: if engine.mode == Mode::Watch {
                        OverlayVisualState::Watching
                    } else {
                        OverlayVisualState::Idle
                    },
                    cursor_visible: engine.mode == Mode::Watch,
                    pill: if engine.mode == Mode::Watch {
                        Some("Watching · 1 FPS".into())
                    } else {
                        None
                    },
                    pill_tone: PillTone::Glacier,
                    x: engine.overlay.x,
                    y: engine.overlay.y,
                    origin_x: engine.overlay.origin_x,
                    origin_y: engine.overlay.origin_y,
                    target_ring: None,
                    typing_caret: None,
                    element_markers: Vec::new(),
                };
                cmds.push(Command::PublishSnapshot);
                return cmds;
            }
            if engine.mode == Mode::Do && !engine.permissions.accessibility {
                engine.status_override = Some((
                    "Accessibility required".into(),
                    "Re-grant Accessibility before resuming".into(),
                ));
                cmds.push(Command::PublishSnapshot);
                return cmds;
            }
            let epoch = engine.bump_epoch(None);
            engine.phase = TaskPhase::Running;
            engine.last_interrupt = None;
            engine.overlay = OverlayState {
                visual: if engine.mode == Mode::Watch {
                    OverlayVisualState::Watching
                } else {
                    OverlayVisualState::Idle
                },
                cursor_visible: engine.mode == Mode::Watch,
                pill: if engine.mode == Mode::Watch {
                    Some("Watching · 1 FPS".into())
                } else {
                    None
                },
                pill_tone: PillTone::Glacier,
                x: engine.overlay.x,
                y: engine.overlay.y,
                origin_x: engine.overlay.origin_x,
                origin_y: engine.overlay.origin_y,
                target_ring: None,
                typing_caret: None,
                element_markers: Vec::new(),
            };
            if engine.mode == Mode::Do {
                engine.gate_open = true;
                engine.overlay = do_active_overlay(&engine.overlay);
                cmds.push(Command::OpenInputGate { epoch });
            }
            cmds.push(Command::PublishSnapshot);
        }

        Event::UpdatePermissions(perms) => {
            let lost_ax = (engine.permissions.accessibility && !perms.accessibility)
                || (engine.permissions.screen_recording && !perms.screen_recording);
            engine.permissions = perms;
            if lost_ax {
                engine.session_scope = None;
            }
            if lost_ax && engine.mode == Mode::Do && engine.phase == TaskPhase::Running {
                return reduce(
                    engine,
                    Event::Interrupt {
                        reason: InterruptReason::PermissionLost,
                        latch_epoch: None,
                    },
                );
            }
            cmds.push(Command::PublishSnapshot);
        }

        Event::SetTranscript(text) => {
            engine.transcript = text;
            cmds.push(Command::PublishSnapshot);
        }

        Event::SyncCursor(pt) => {
            engine.overlay.x = pt.x;
            engine.overlay.y = pt.y;
        }

        Event::SetElementMarkers(markers) => {
            if engine.dev_mode && !engine.standby && engine.mode != Mode::Talk {
                engine.overlay.element_markers = markers.into_iter().take(48).collect();
                cmds.push(Command::PublishSnapshot);
            }
        }

        Event::RefreshSnapshot => {
            cmds.push(Command::PublishSnapshot);
        }

        Event::SetOverlayPreview(visual) => {
            if !engine.dev_mode {
                return cmds;
            }
            engine.standby = visual == OverlayVisualState::Idle;
            engine.overlay = match visual {
                OverlayVisualState::Idle => OverlayState::default(),
                OverlayVisualState::Listening => {
                    engine.mode = Mode::Talk;
                    OverlayState {
                        visual,
                        cursor_visible: false,
                        ..OverlayState::default()
                    }
                }
                OverlayVisualState::Watching => {
                    engine.mode = Mode::Watch;
                    OverlayState {
                        visual,
                        cursor_visible: true,
                        x: 520.0,
                        y: 260.0,
                        pill: Some("Watching · 1 FPS".into()),
                        pill_tone: PillTone::Glacier,
                        target_ring: None,
                        typing_caret: None,
                        ..OverlayState::default()
                    }
                }
                OverlayVisualState::Preview => {
                    engine.mode = Mode::Do;
                    OverlayState {
                        visual,
                        cursor_visible: true,
                        x: 540.0,
                        y: 220.0,
                        pill: Some("Click “Overdue”".into()),
                        pill_tone: PillTone::Cobalt,
                        target_ring: Some(Rect {
                            x: 470.0,
                            y: 202.0,
                            width: 108.0,
                            height: 32.0,
                        }),
                        typing_caret: None,
                        ..OverlayState::default()
                    }
                }
                OverlayVisualState::Typing => {
                    engine.mode = Mode::Do;
                    OverlayState {
                        visual,
                        cursor_visible: false,
                        x: 420.0,
                        y: 340.0,
                        pill: Some("Typing in Safari".into()),
                        pill_tone: PillTone::Cobalt,
                        target_ring: None,
                        typing_caret: Some(Point { x: 420.0, y: 340.0 }),
                        ..OverlayState::default()
                    }
                }
                OverlayVisualState::Paused => paused_overlay(
                    &OverlayState {
                        x: 540.0,
                        y: 220.0,
                        ..OverlayState::default()
                    },
                    "Paused · Your mouse",
                ),
            };
            cmds.push(Command::PublishSnapshot);
        }
    }

    cmds
}

fn apply_action_overlay(engine: &mut TaskEngine, proposal: &Proposal) {
    match &proposal.action {
        ActionKind::TypeText { .. } => {
            let pt = proposal
                .target
                .map(Rect::center)
                .unwrap_or(Point {
                    x: engine.overlay.x,
                    y: engine.overlay.y,
                });
            engine.overlay = OverlayState {
                visual: OverlayVisualState::Typing,
                cursor_visible: false,
                x: pt.x,
                y: pt.y,
                origin_x: engine.overlay.origin_x,
                origin_y: engine.overlay.origin_y,
                pill: Some(proposal.label.clone()),
                pill_tone: PillTone::Cobalt,
                target_ring: proposal.target,
                typing_caret: Some(pt),
                element_markers: engine.overlay.element_markers.clone(),
            };
        }
        ActionKind::Move { .. }
        | ActionKind::Click { .. }
        | ActionKind::DoubleClick { .. } => {
            // Keep the current cursor coordinate here; `on_dispatch` streams
            // the interpolated glide from the live OS cursor to the target so
            // the overlay arrow does not teleport ahead during pre-checks.
            let (x, y) = fallback_coord(engine.overlay.x, engine.overlay.y);
            engine.overlay = OverlayState {
                visual: OverlayVisualState::Preview,
                cursor_visible: true,
                x,
                y,
                origin_x: engine.overlay.origin_x,
                origin_y: engine.overlay.origin_y,
                pill: Some(proposal.label.clone()),
                pill_tone: PillTone::Cobalt,
                target_ring: proposal.target,
                typing_caret: None,
                element_markers: engine.overlay.element_markers.clone(),
            };
        }
        _ => {
            engine.overlay.pill = Some(proposal.label.clone());
            engine.overlay.pill_tone = PillTone::Cobalt;
        }
    }
}

fn do_active_overlay(prev: &OverlayState) -> OverlayState {
    let (x, y) = fallback_coord(prev.x, prev.y);
    OverlayState {
        visual: OverlayVisualState::Preview,
        cursor_visible: true,
        x,
        y,
        origin_x: prev.origin_x,
        origin_y: prev.origin_y,
        pill: Some("Do · Active".into()),
        pill_tone: PillTone::Cobalt,
        target_ring: None,
        typing_caret: None,
        element_markers: Vec::new(),
    }
}

fn fallback_coord(x: f64, y: f64) -> (f64, f64) {
    if x == 0.0 && y == 0.0 {
        (240.0, 180.0)
    } else {
        (x, y)
    }
}

fn paused_overlay(prev: &OverlayState, label: &str) -> OverlayState {
    // Per docs/architecture.html, hide the assistant cursor arrow during takeover
    // so it never competes with the user's real pointer, while keeping the
    // non-blocking `Paused · Your mouse` pill from docs/brand-mockups.html.
    let (x, y) = fallback_coord(prev.x, prev.y);
    OverlayState {
        visual: OverlayVisualState::Paused,
        cursor_visible: false,
        x,
        y,
        origin_x: prev.origin_x,
        origin_y: prev.origin_y,
        pill: Some(label.into()),
        pill_tone: PillTone::Paused,
        target_ring: None,
        typing_caret: None,
        element_markers: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::latch::StopLatch;
    use crate::state::EffectKind;

    fn sample_brief(rev: u64) -> TaskBrief {
        TaskBrief {
            task_id: "task-1".into(),
            revision: rev,
            goal: "Filter overdue invoices".into(),
            allowed_apps: vec!["Safari".into(), "TextEdit".into()],
            prohibited: vec!["pay".into()],
            success_check: "Overdue rows visible".into(),
        }
    }

    fn sample_proposal(rev: u64, epoch: u64, step: &str, effect: EffectKind) -> Proposal {
        Proposal {
            task_id: "task-1".into(),
            revision: rev,
            epoch,
            step_id: step.into(),
            observation_id: "obs-1".into(),
            label: "Click “Overdue”".into(),
            target: Some(Rect {
                x: 100.0,
                y: 200.0,
                width: 80.0,
                height: 28.0,
            }),
            action: ActionKind::Click {
                at: Point { x: 140.0, y: 214.0 },
            },
            effect,
            expected_result: "Overdue filter selected".into(),
        }
    }

    fn armed_engine() -> TaskEngine {
        let mut e = TaskEngine::new(false);
        e.permissions = PermissionsState {
            accessibility: true,
            screen_recording: true,
            microphone: true,
        };
        reduce(&mut e, Event::SetMode(Mode::Do));
        reduce(&mut e, Event::StartTask { brief: sample_brief(1) });
        let rev = e.revision;
        reduce(&mut e, Event::ApproveBrief { revision: rev });
        assert!(e.gate_open);
        assert_eq!(e.phase, TaskPhase::Running);
        e
    }

    fn has_dispatch(cmds: &[Command]) -> bool {
        cmds.iter().any(|c| matches!(c, Command::DispatchAction(_)))
    }

    #[test]
    fn delayed_voice_resume_cannot_undo_a_new_takeover() {
        let mut e = armed_engine();
        let pause = || Event::Interrupt {
            reason: InterruptReason::PhysicalMouse,
            latch_epoch: None,
        };
        reduce(&mut e, pause());
        let old = e.epoch;
        reduce(&mut e, pause());
        reduce(&mut e, Event::ResumeAt { epoch: old });
        assert!(!e.gate_open);
        let epoch = e.epoch;
        reduce(&mut e, Event::ResumeAt { epoch });
        assert!(e.gate_open);
    }

    fn session_engine() -> TaskEngine {
        let mut e = armed_engine();
        reduce(
            &mut e,
            Event::StartTask {
                brief: sample_brief(2),
            },
        );
        reduce(&mut e, Event::ApproveSession { revision: 2 });
        assert!(e.snapshot().session_approved && e.gate_open);
        e
    }

    #[test]
    fn session_reuses_routine_scope_but_never_sensitive_consent() {
        for effect in [EffectKind::Send, EffectKind::Pay, EffectKind::Delete] {
            let mut e = session_engine();
            let mut next = sample_brief(3);
            next.allowed_apps = vec!["Safari".into()];
            next.goal = "Inspect another page".into();
            let cmds = reduce(&mut e, Event::StartTask { brief: next });
            assert!(cmds.contains(&Command::OpenInputGate { epoch: e.epoch }));
            let proposal = sample_proposal(e.revision, e.epoch, "review", effect);
            let cmds = reduce(
                &mut e,
                Event::SubmitProposal {
                    proposal,
                    now_ms: 1,
                    target_context: "Safari".into(),
                },
            );
            assert!(!has_dispatch(&cmds));
            assert!(e.pending_consent.is_some() && !e.gate_open);
            reduce(
                &mut e,
                Event::ReviseTask {
                    brief: sample_brief(4),
                },
            );
            assert!(e.pending_consent.is_some() && !e.gate_open);
        }
    }

    #[test]
    fn session_cannot_widen_scope_or_cross_standby_pause_or_stop() {
        for change in 0..3 {
            let mut e = session_engine();
            let mut next = sample_brief(3);
            match change {
                0 => next.allowed_apps.push("Mail".into()),
                1 => next.allowed_apps.clear(),
                _ => next.prohibited.clear(),
            }
            reduce(&mut e, Event::ReviseTask { brief: next });
            assert_eq!(e.phase, TaskPhase::Ready);
            assert!(!e.snapshot().session_approved && !e.gate_open);
        }
        let mut e = session_engine();
        reduce(
            &mut e,
            Event::Interrupt {
                reason: InterruptReason::PauseButton,
                latch_epoch: None,
            },
        );
        reduce(
            &mut e,
            Event::ReviseTask {
                brief: sample_brief(3),
            },
        );
        assert_eq!(e.phase, TaskPhase::Paused);
        assert!(!e.gate_open);
        reduce(&mut e, Event::EnterStandby);
        reduce(&mut e, Event::Wake);
        reduce(&mut e, Event::Resume);
        assert!(!e.snapshot().session_approved && !e.gate_open);
        let mut e = session_engine();
        reduce(
            &mut e,
            Event::Interrupt {
                reason: InterruptReason::StopButton,
                latch_epoch: None,
            },
        );
        assert!(!e.snapshot().session_approved && !e.gate_open);
    }

    #[test]
    fn pause_cannot_approve_a_revision_or_revive_a_stopped_run() {
        let mut e = armed_engine();
        reduce(
            &mut e,
            Event::ReviseTask {
                brief: sample_brief(1),
            },
        );
        let revision = e.revision;
        assert_eq!(e.brief.as_ref().unwrap().revision, revision);
        let pause = || Event::Interrupt {
            reason: InterruptReason::PauseButton,
            latch_epoch: None,
        };
        reduce(&mut e, pause());
        reduce(&mut e, Event::Resume);
        assert_eq!(e.phase, TaskPhase::Ready);
        assert!(!e.gate_open);
        reduce(&mut e, Event::ApproveBrief { revision });
        assert!(e.gate_open);
        reduce(
            &mut e,
            Event::Interrupt {
                reason: InterruptReason::StopButton,
                latch_epoch: None,
            },
        );
        reduce(&mut e, pause());
        reduce(&mut e, Event::ApproveBrief { revision });
        assert!(e.standby && !e.gate_open);
        reduce(&mut e, Event::ToggleStandby);
        assert_eq!(e.phase, TaskPhase::Idle);
        assert!(e.brief.is_none());
    }

    #[test]
    fn rapid_hotkeys_emit_ordered_transport_changes_without_snapshot_reads() {
        let mut e = TaskEngine::default();
        for (event, expected) in [
            (Event::BeginHold, Command::StartLive),
            (Event::EndHold, Command::StopLive),
            (Event::ToggleStandby, Command::StartLive),
            (Event::ToggleStandby, Command::StopLive),
        ] {
            assert!(reduce(&mut e, event).contains(&expected));
        }
        assert!(reduce(&mut e, Event::EndHold).is_empty());
        assert!(e.standby);
        assert!(!reduce(&mut e, Event::Wake).contains(&Command::StartLive));
        assert!(reduce(&mut e, Event::BeginHold).is_empty());
        assert!(reduce(&mut e, Event::EndHold).is_empty());
        assert!(!e.standby);
        assert!(reduce(
            &mut e,
            Event::Interrupt {
                reason: InterruptReason::StopPhrase,
                latch_epoch: None,
            }
        )
        .contains(&Command::StopLive));
        reduce(&mut e, Event::SetMode(Mode::Talk));
        assert_eq!(e.phase, TaskPhase::Idle);
    }

    #[test]
    fn standby_is_idempotent_and_blocks_resume_and_approval() {
        let mut e = armed_engine();
        reduce(&mut e, Event::EnterStandby);
        reduce(&mut e, Event::EnterStandby);
        reduce(&mut e, Event::Resume);
        reduce(&mut e, Event::ApproveBrief { revision: 1 });
        assert!(e.standby && !e.gate_open);
        reduce(&mut e, Event::Wake);
        reduce(&mut e, Event::Wake);
        assert!(!e.standby && !e.gate_open);
        reduce(&mut e, Event::SetMode(Mode::Talk));
        reduce(&mut e, Event::SetMode(Mode::Do));
        reduce(&mut e, Event::Resume);
        assert_eq!(e.phase, TaskPhase::Ready);
        assert!(!e.gate_open);
    }

    #[test]
    fn completed_task_cannot_be_rearmed_by_wake_pause_resume() {
        let mut e = armed_engine();
        let epoch = e.epoch;
        reduce(&mut e, Event::TaskCompleted { epoch });
        reduce(&mut e, Event::EnterStandby);
        reduce(&mut e, Event::Wake);
        reduce(&mut e, Event::Interrupt {
            reason: InterruptReason::PauseButton,
            latch_epoch: None,
        });
        reduce(&mut e, Event::Resume);
        assert!(!e.gate_open);
        assert_eq!(e.phase, TaskPhase::Idle);
    }

    #[test]
    fn starts_idle_with_closed_gate() {
        let e = TaskEngine::new(false);
        assert!(!e.gate_open);
        assert_eq!(e.phase, TaskPhase::Idle);
        assert_eq!(e.mode, Mode::Talk);
        assert!(e.brief.is_none());
    }

    #[test]
    fn stale_epoch_proposal_emits_zero_writes() {
        let mut e = armed_engine();
        let old_epoch = e.epoch;
        let rev = e.revision;

        let cmds = reduce(
            &mut e,
            Event::Interrupt {
                reason: InterruptReason::PhysicalMouse,
                latch_epoch: None,
            },
        );
        assert!(!e.gate_open);
        assert!(!e.overlay.cursor_visible);
        assert_eq!(e.overlay.pill.as_deref(), Some("Paused · Your mouse"));
        assert!(cmds.iter().any(|c| matches!(
            c,
            Command::CloseInputGate {
                release_held_input: true,
                ..
            }
        )));

        // Even if a model reply from before takeover arrives after resume, reject it.
        reduce(&mut e, Event::Resume);
        assert!(e.gate_open);
        assert!(e.epoch > old_epoch);

        let late = sample_proposal(rev, old_epoch, "step-1", EffectKind::Navigate);
        let cmds = reduce(
            &mut e,
            Event::SubmitProposal {
                proposal: late,
                now_ms: 1000,
                target_context: "Safari".into(),
            },
        );
        assert!(!has_dispatch(&cmds));
    }

    #[test]
    fn serializes_input_and_blocks_dispatch_during_verification() {
        let mut e = armed_engine();
        let (epoch, rev) = (e.epoch, e.revision);
        let submit = |id| Event::SubmitProposal {
            proposal: sample_proposal(rev, epoch, id, EffectKind::Edit),
            now_ms: 0,
            target_context: String::new(),
        };
        let ack = |id: &str| Event::ActionVerified {
            epoch,
            step_id: id.into(),
            summary: String::new(),
            now_ms: 0,
        };
        assert!(has_dispatch(&reduce(&mut e, submit("first"))));
        assert!(!has_dispatch(&reduce(&mut e, submit("second"))));
        assert!(reduce(&mut e, ack("second")).is_empty());
        assert!(has_dispatch(&reduce(&mut e, ack("first"))));
        assert!(reduce(&mut e, ack("first")).is_empty());
        reduce(&mut e, ack("second"));
        assert_eq!(e.completed_steps, 2);
        reduce(
            &mut e,
            Event::BeginVerification {
                epoch,
                completed: 2,
            },
        );
        assert!(!e.gate_open);
        assert!(!has_dispatch(&reduce(&mut e, submit("third"))));
        reduce(&mut e, Event::TaskCompleted { epoch });
        assert_eq!(e.phase, TaskPhase::Verified);
    }

    #[test]
    fn mid_batch_consent_refreshes_ttl_from_step_verification_time() {
        let mut e = armed_engine();
        let (epoch, rev) = (e.epoch, e.revision);
        let p1 = sample_proposal(rev, epoch, "b1", EffectKind::Navigate);
        let p2 = sample_proposal(rev, epoch, "b2", EffectKind::Send);
        let cmds = reduce(
            &mut e,
            Event::SubmitBatch {
                proposals: vec![p1, p2],
                now_ms: 1_000,
                target_context: "Batch".into(),
            },
        );
        assert!(has_dispatch(&cmds));

        // Step 1 finishes 90 seconds later (past the original 60s TTL of t=1_000).
        reduce(
            &mut e,
            Event::ActionVerified {
                epoch,
                step_id: "b1".into(),
                summary: "done".into(),
                now_ms: 91_000,
            },
        );
        let req = e.pending_consent.clone().expect("b2 should open consent sheet");
        assert_eq!(req.expires_at_ms, 91_000 + CONSENT_TTL_MS);
        // Approving 10s after presentation succeeds (does NOT falsely expire).
        let approve_cmds = reduce(
            &mut e,
            Event::ConsentDecision {
                request_id: req.id,
                approved: true,
                channel: ApprovalChannel::Voice,
                now_ms: 101_000,
            },
        );
        assert!(has_dispatch(&approve_cmds));
    }

    #[test]
    fn duplicate_step_id_is_rejected() {
        let mut e = armed_engine();
        let p = sample_proposal(e.revision, e.epoch, "step-dup", EffectKind::Navigate);

        let first = reduce(
            &mut e,
            Event::SubmitProposal {
                proposal: p.clone(),
                now_ms: 1000,
                target_context: "Safari".into(),
            },
        );
        assert!(has_dispatch(&first));

        let second = reduce(
            &mut e,
            Event::SubmitProposal {
                proposal: p,
                now_ms: 1050,
                target_context: "Safari".into(),
            },
        );
        assert!(!has_dispatch(&second));
    }

    #[test]
    fn stop_during_typing_blocks_further_chunks_and_resume() {
        let mut e = armed_engine();
        let epoch = e.epoch;
        reduce(
            &mut e,
            Event::ActionChunkTyped {
                epoch,
                step_id: "type-1".into(),
                chars_done: 4,
                total_chars: 20,
                caret: Some(Point { x: 10.0, y: 20.0 }),
            },
        );
        assert_eq!(e.overlay.visual, OverlayVisualState::Typing);

        reduce(
            &mut e,
            Event::Interrupt {
                reason: InterruptReason::Escape,
                latch_epoch: None,
            },
        );
        assert_eq!(e.phase, TaskPhase::Stopped);
        assert!(!e.gate_open);

        // Resume cannot revive a hard-stopped run.
        reduce(&mut e, Event::Resume);
        assert_eq!(e.phase, TaskPhase::Stopped);
        assert!(!e.gate_open);

        // Late chunk is ignored.
        let cmds = reduce(
            &mut e,
            Event::ActionChunkTyped {
                epoch,
                step_id: "type-1".into(),
                chars_done: 8,
                total_chars: 20,
                caret: None,
            },
        );
        assert!(cmds.is_empty());
    }

    #[test]
    fn permission_loss_revokes_running_task_and_blocks_resume() {
        let mut e = armed_engine();
        let cmds = reduce(
            &mut e,
            Event::UpdatePermissions(PermissionsState {
                accessibility: false,
                screen_recording: true,
                microphone: true,
            }),
        );
        assert!(!e.gate_open);
        assert_eq!(e.phase, TaskPhase::Paused);
        assert_eq!(e.last_interrupt, Some(InterruptReason::PermissionLost));
        assert!(cmds.iter().any(|c| matches!(
            c,
            Command::CloseInputGate {
                release_held_input: true,
                ..
            }
        )));

        reduce(&mut e, Event::Resume);
        assert!(!e.gate_open);
        assert_eq!(e.phase, TaskPhase::Paused);
    }

    #[test]
    fn pay_and_delete_reject_voice_approval_and_expire() {
        let mut e = armed_engine();
        let pay = sample_proposal(e.revision, e.epoch, "pay-1", EffectKind::Pay);
        let cmds = reduce(
            &mut e,
            Event::SubmitProposal {
                proposal: pay,
                now_ms: 1000,
                target_context: "Safari".into(),
            },
        );
        assert!(!has_dispatch(&cmds));
        let req_id = e.pending_consent.as_ref().unwrap().id.clone();

        // Voice approval must be rejected without dismissing or dispatching.
        let cmds = reduce(
            &mut e,
            Event::ConsentDecision {
                request_id: req_id.clone(),
                approved: true,
                channel: ApprovalChannel::Voice,
                now_ms: 2000,
            },
        );
        assert!(!has_dispatch(&cmds));
        assert!(e.pending_consent.is_some());

        // Expired click approval must fail closed.
        let cmds = reduce(
            &mut e,
            Event::ConsentDecision {
                request_id: req_id,
                approved: true,
                channel: ApprovalChannel::Click,
                now_ms: 1000 + CONSENT_TTL_MS + 1,
            },
        );
        assert!(!has_dispatch(&cmds));
        assert!(!e.gate_open);
        assert_eq!(e.phase, TaskPhase::Paused);
    }

    #[test]
    fn send_allows_voice_approval_while_fresh() {
        let mut e = armed_engine();
        let send = sample_proposal(e.revision, e.epoch, "send-1", EffectKind::Send);
        let cmds = reduce(
            &mut e,
            Event::SubmitProposal {
                proposal: send,
                now_ms: 1000,
                target_context: "Mail.app".into(),
            },
        );
        // Gate must suspend while awaiting consent so moving the mouse doesn't dismiss it.
        assert!(!e.gate_open);
        assert!(cmds.iter().any(|c| matches!(c, Command::CloseInputGate { .. })));

        let req_id = e.pending_consent.as_ref().unwrap().id.clone();
        let cmds = reduce(
            &mut e,
            Event::ConsentDecision {
                request_id: req_id,
                approved: true,
                channel: ApprovalChannel::Voice,
                now_ms: 1500,
            },
        );
        assert!(e.gate_open);
        assert!(cmds.iter().any(|c| matches!(c, Command::OpenInputGate { .. })));
        assert!(has_dispatch(&cmds));
        assert!(e.pending_consent.is_none());
    }

    #[test]
    fn status_override_survives_passive_refresh() {
        let mut e = TaskEngine::new(false);
        reduce(&mut e, Event::SetMode(Mode::Do));
        reduce(&mut e, Event::StartTask { brief: sample_brief(1) });
        let rev = e.revision;
        // Accessibility is false -> sets status_override.
        reduce(&mut e, Event::ApproveBrief { revision: rev });
        assert!(e.status_override.is_some());
        reduce(&mut e, Event::RefreshSnapshot);
        reduce(&mut e, Event::SetTranscript(Some("hello".into())));
        assert!(e.status_override.is_some());
        // User-initiated mode change clears it.
        reduce(&mut e, Event::SetMode(Mode::Talk));
        assert!(e.status_override.is_none());
    }

    #[test]
    fn negative_monitor_coordinates_are_not_clamped() {
        let prev = OverlayState {
            x: -640.0,
            y: -220.0,
            ..OverlayState::default()
        };
        let paused = paused_overlay(&prev, "Paused · Your mouse");
        assert_eq!(paused.x, -640.0);
        assert_eq!(paused.y, -220.0);
    }

    #[test]
    fn watch_mode_never_dispatches_actions() {
        let mut e = armed_engine();
        reduce(&mut e, Event::SetMode(Mode::Watch));
        assert!(!e.gate_open);
        let p = sample_proposal(e.revision, e.epoch, "watch-1", EffectKind::Navigate);
        let cmds = reduce(
            &mut e,
            Event::SubmitProposal {
                proposal: p,
                now_ms: 1000,
                target_context: "Safari".into(),
            },
        );
        assert!(!has_dispatch(&cmds));
    }

    #[test]
    fn stop_latch_is_atomic_across_trip_and_open() {
        let latch = StopLatch::new();
        assert!(!latch.is_open());
        assert_eq!(latch.epoch(), 1);
        assert!(latch.open_for_epoch(1));
        assert!(latch.allows(1));
        assert!(!latch.allows(2));

        let next = latch.trip();
        assert_eq!(next, 2);
        assert!(!latch.is_open());
        assert!(!latch.allows(1));
        assert!(!latch.allows(2));
        // Opening with stale epoch fails.
        assert!(!latch.open_for_epoch(1));
        assert!(latch.open_for_epoch(2));
        assert!(latch.allows(2));
    }

    #[test]
    fn resume_without_brief_exits_paused_to_idle_with_gate_closed() {
        let mut e = TaskEngine::new(false);
        e.standby = false;
        e.mode = Mode::Talk;
        reduce(
            &mut e,
            Event::Interrupt {
                reason: InterruptReason::PauseButton,
                latch_epoch: None,
            },
        );
        assert_eq!(e.phase, TaskPhase::Paused);
        assert!(e.brief.is_none());

        reduce(&mut e, Event::Resume);
        assert_eq!(e.phase, TaskPhase::Idle);
        assert!(!e.standby);
        assert!(!e.gate_open);
        assert!(e.last_interrupt.is_none());
        assert_eq!(e.overlay.visual, OverlayVisualState::Idle);
    }

    #[test]
    fn approving_brief_from_watch_mode_promotes_to_do_and_opens_gate() {
        let mut e = TaskEngine::default();
        reduce(
            &mut e,
            Event::UpdatePermissions(PermissionsState {
                accessibility: true,
                screen_recording: true,
                microphone: true,
            }),
        );
        reduce(&mut e, Event::SetMode(Mode::Watch));
        let rev = e.revision + 1;
        reduce(&mut e, Event::StartTask { brief: sample_brief(rev) });
        assert_eq!(e.mode, Mode::Watch);
        assert_eq!(e.phase, TaskPhase::Ready);
        assert!(!e.gate_open);
        reduce(&mut e, Event::ApproveSession { revision: rev });
        assert_eq!(e.mode, Mode::Do);
        assert_eq!(e.phase, TaskPhase::Running);
        assert!(e.gate_open);
        assert!(e.snapshot().session_approved);
    }

    #[test]
    fn action_failed_keeps_run_armed_cancels_batch_tail_and_allows_retry() {
        let mut e = armed_engine();
        let rev = e.revision;
        let epoch = e.epoch;
        let p1 = sample_proposal(rev, epoch, "s-1", EffectKind::Navigate);
        let p2 = sample_proposal(rev, epoch, "s-2", EffectKind::Navigate);
        let cmds = reduce(
            &mut e,
            Event::SubmitBatch {
                proposals: vec![p1, p2],
                now_ms: 1_000,
                target_context: "Chrome".into(),
            },
        );
        assert!(cmds.iter().any(|c| matches!(c, Command::DispatchAction(_))));
        assert!(e.scheduler.busy());
        assert_eq!(e.scheduler.pending_len(), 1);

        // Routine failure must NOT pause or close the gate, must cancel s-2, and must free scheduler.
        let fail_cmds = reduce(
            &mut e,
            Event::ActionFailed {
                epoch,
                step_id: "s-1".into(),
                reason: "Target shifted while page loaded".into(),
            },
        );
        assert_eq!(fail_cmds, vec![Command::PublishSnapshot]);
        assert_eq!(e.phase, TaskPhase::Running);
        assert!(e.gate_open);
        assert_eq!(e.epoch, epoch);
        assert!(!e.scheduler.busy());
        assert_eq!(e.scheduler.pending_len(), 0);
        let snap = e.snapshot();
        assert!(snap.failed_steps.contains(&"s-1".to_string()));
        assert!(snap.cancelled_steps.contains(&"s-2".to_string()));
        assert_eq!(
            snap.last_step_error.as_deref(),
            Some("Target shifted while page loaded")
        );

        // Subsequent retry on the same epoch dispatches cleanly without needing Resume.
        let p3 = sample_proposal(rev, epoch, "s-3", EffectKind::Navigate);
        let retry_cmds = reduce(
            &mut e,
            Event::SubmitProposal {
                proposal: p3,
                now_ms: 1_200,
                target_context: "Chrome".into(),
            },
        );
        assert!(retry_cmds.iter().any(|c| matches!(c, Command::DispatchAction(_))));
    }

    #[test]
    fn element_markers_hidden_in_production_and_cleared_after_preview_or_step() {
        let marker = ElementMarker {
            id: 1,
            label: "Search".into(),
            rect: Rect {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 30.0,
            },
        };

        // Production (dev_mode = false): SetElementMarkers is completely suppressed.
        let mut prod = TaskEngine::new(false);
        reduce(&mut prod, Event::SetMode(Mode::Do));
        reduce(&mut prod, Event::SetElementMarkers(vec![marker.clone()]));
        assert!(prod.snapshot().overlay.element_markers.is_empty());

        // Dev/sim mode (dev_mode = true): markers render when set, then clear on PreviewTarget and ActionVerified.
        let mut dev = TaskEngine::new(true);
        reduce(
            &mut dev,
            Event::UpdatePermissions(PermissionsState {
                accessibility: true,
                screen_recording: true,
                microphone: true,
            }),
        );
        reduce(&mut dev, Event::SetMode(Mode::Do));
        let rev = 1;
        reduce(&mut dev, Event::StartTask { brief: sample_brief(rev) });
        reduce(&mut dev, Event::ApproveBrief { revision: rev });
        let epoch = dev.epoch;

        reduce(&mut dev, Event::SetElementMarkers(vec![marker.clone()]));
        assert_eq!(dev.snapshot().overlay.element_markers.len(), 1);

        // PreviewTarget ("Highlight the boat") clears old Set-of-Mark boxes.
        reduce(
            &mut dev,
            Event::PreviewTarget {
                epoch,
                revision: rev,
                label: "The boat".into(),
                rect: marker.rect,
                at: marker.rect.center(),
            },
        );
        assert!(dev.snapshot().overlay.element_markers.is_empty());

        // ActionVerified also clears any dev-mode markers.
        reduce(&mut dev, Event::SetElementMarkers(vec![marker]));
        assert_eq!(dev.snapshot().overlay.element_markers.len(), 1);
        let p = sample_proposal(rev, epoch, "s-1", EffectKind::Navigate);
        reduce(
            &mut dev,
            Event::SubmitProposal {
                proposal: p,
                now_ms: 100,
                target_context: "Chrome".into(),
            },
        );
        reduce(
            &mut dev,
            Event::ActionVerified {
                epoch,
                step_id: "s-1".into(),
                summary: "done".into(),
                now_ms: 200,
            },
        );
        assert!(dev.snapshot().overlay.element_markers.is_empty());
    }
}
