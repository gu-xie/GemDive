use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::latch::StopLatch;
use crate::reducer::{reduce, Command, Event, TaskEngine};
use crate::state::{ConsentRequest, InterruptReason, Proposal, TaskSnapshot};

/// Effect sink implemented by the Tauri shell (or mocks in integration tests).
pub trait CommandHandler: Send + Sync + 'static {
    fn on_release_held_input(&self);
    fn on_dispatch(&self, proposal: Proposal, token: CancellationToken);
    fn on_show_consent(&self, request: ConsentRequest);
    fn on_dismiss_consent(&self);
    fn on_flush_audio(&self);
    fn on_start_live(&self);
    fn on_stop_live(&self);
    fn on_snapshot(&self, snapshot: &TaskSnapshot);
}

/// Cloneable handle for sending events to the single-writer task controller
/// and reading the latest immutable UI snapshot.
#[derive(Clone)]
pub struct TaskHandle {
    planners: Arc<AtomicUsize>,
    tx: mpsc::UnboundedSender<Event>,
    snapshots: watch::Receiver<TaskSnapshot>,
    latch: StopLatch,
}

/// Bind async planning to the approved task before spawning or awaiting work.
pub struct PlanningRun {
    planners: Arc<AtomicUsize>,
    epoch: u64,
    revision: u64,
    task: Option<String>,
    snapshots: watch::Receiver<TaskSnapshot>,
}
impl Drop for PlanningRun {
    fn drop(&mut self) {
        self.planners.fetch_sub(1, Ordering::AcqRel);
    }
}
impl PlanningRun {
    pub fn matches(&self, s: &TaskSnapshot) -> bool {
        self.epoch == s.epoch
            && self.revision == s.revision
            && self.task.as_deref() == s.active_brief.as_ref().map(|b| b.task_id.as_str())
    }
    pub async fn cancelled(&self) {
        let mut rx = self.snapshots.clone();
        let _ = rx.wait_for(|s| !self.matches(s)).await;
    }
}
impl TaskHandle {
    pub fn planning(&self) -> bool {
        self.planners.load(Ordering::Acquire) > 0
    }
    pub fn begin_planning(&self) -> PlanningRun {
        self.planners.fetch_add(1, Ordering::AcqRel);
        let s = self.snapshot();
        PlanningRun {
            planners: self.planners.clone(),
            epoch: s.epoch,
            revision: s.revision,
            task: s.active_brief.map(|b| b.task_id),
            snapshots: self.subscribe(),
        }
    }
    pub fn send(&self, event: Event) {
        let _ = self.tx.send(event);
    }

    /// Immediately trips the lock-free `StopLatch` before queuing the reducer
    /// interrupt event, so input dispatch halts even if the Tokio runtime or UI
    /// thread is congested.
    pub fn interrupt_now(&self, reason: InterruptReason) -> u64 {
        let epoch = self.latch.trip();
        let _ = self.tx.send(Event::Interrupt {
            reason,
            latch_epoch: Some(epoch),
        });
        epoch
    }

    pub fn latch(&self) -> &StopLatch {
        &self.latch
    }

    pub fn snapshot(&self) -> TaskSnapshot {
        self.snapshots.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<TaskSnapshot> {
        self.snapshots.clone()
    }
}

/// Single-writer Tokio loop owning the `TaskEngine`.
pub struct TaskController {
    engine: TaskEngine,
    rx: mpsc::UnboundedReceiver<Event>,
    snapshots: watch::Sender<TaskSnapshot>,
    latch: StopLatch,
    handler: Arc<dyn CommandHandler>,
    active_token: CancellationToken,
}

impl TaskController {
    pub fn spawn(dev_mode: bool, latch: StopLatch, handler: Arc<dyn CommandHandler>) -> TaskHandle {
        Self::spawn_on(&tokio::runtime::Handle::current(), dev_mode, latch, handler)
    }

    pub fn spawn_on(
        rt: &tokio::runtime::Handle,
        dev_mode: bool,
        latch: StopLatch,
        handler: Arc<dyn CommandHandler>,
    ) -> TaskHandle {
        let engine = TaskEngine::new(dev_mode);
        let initial = engine.snapshot();
        let (tx, rx) = mpsc::unbounded_channel();
        let (snap_tx, snap_rx) = watch::channel(initial);

        let controller = Self {
            engine,
            rx,
            snapshots: snap_tx,
            latch: latch.clone(),
            handler,
            active_token: CancellationToken::new(),
        };

        rt.spawn(controller.run());

        TaskHandle {
            planners: Arc::default(),
            tx,
            snapshots: snap_rx,
            latch,
        }
    }

    async fn run(mut self) {
        while let Some(event) = self.rx.recv().await {
            let cmds = reduce(&mut self.engine, event);
            for cmd in cmds {
                match cmd {
                    Command::StartLive => self.handler.on_start_live(),
                    Command::StopLive => self.handler.on_stop_live(),
                    Command::CloseInputGate {
                        epoch,
                        release_held_input,
                    } => {
                        self.latch.close_at(epoch);
                        if release_held_input {
                            self.handler.on_release_held_input();
                        }
                    }
                    Command::OpenInputGate { epoch } => {
                        self.latch.close_at(epoch);
                        if !self.latch.open_for_epoch(epoch) {
                            // A newer nonblocking trip beat us; stay closed and
                            // publish the corrected state.
                            self.engine.gate_open = false;
                        }
                    }
                    Command::CancelInFlight { flush_audio, .. } => {
                        self.active_token.cancel();
                        self.active_token = CancellationToken::new();
                        if flush_audio {
                            self.handler.on_flush_audio();
                        }
                    }
                    Command::DispatchAction(proposal) => {
                        if self.latch.allows(proposal.epoch) {
                            let token = self.active_token.child_token();
                            self.handler.on_dispatch(proposal, token);
                        }
                    }
                    Command::ShowConsent(req) => {
                        self.handler.on_show_consent(req);
                    }
                    Command::DismissConsent => {
                        self.handler.on_dismiss_consent();
                    }
                    Command::PublishSnapshot => {
                        let snap = self.engine.snapshot();
                        let _ = self.snapshots.send(snap.clone());
                        self.handler.on_snapshot(&snap);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn replacement_cancels_pending_planner_before_dispatch() {
        let mut snapshot = TaskEngine::default().snapshot();
        let (tx, rx) = watch::channel(snapshot.clone());
        let h = TaskHandle {
            tx: mpsc::unbounded_channel().0,
            snapshots: rx,
            latch: StopLatch::new(),
            planners: Arc::default(),
        };
        let run = h.begin_planning();
        assert!(h.planning());
        snapshot.revision += 1;
        assert!(!run.matches(&snapshot));
        snapshot.revision -= 1;
        snapshot.epoch += 1;
        tx.send(snapshot).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), run.cancelled())
            .await
            .unwrap();
        drop(run);
        assert!(!h.planning());
    }
}
