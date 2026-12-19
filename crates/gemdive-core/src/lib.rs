pub mod controller;
pub mod guard;
pub mod latch;
pub mod local_cmd;
pub mod memory;
pub mod reducer;
pub mod sim;
pub mod skills;
pub mod state;

pub use controller::{CommandHandler, TaskController, TaskHandle};
pub use guard::{validate_batch, GuardError};
pub use latch::StopLatch;
pub use local_cmd::{parse_local_command, LocalCommand};
pub use memory::{
    contains_secret_material, MemoryEntry, MemoryError, MemoryStore, SavedSkill, SkillStepTemplate,
    TaskCheckpoint, UsageEntry, UsageTotals,
};
pub use reducer::{reduce, Command, Event, TaskEngine};
pub use skills::{
    compile_batch_steps, compile_skill_batch, format_session_context, parse_step_templates,
    BatchCompileContext, SkillError,
};
pub use state::{
    ActionKind, ApprovalChannel, ConsentRequest, EffectKind, ElementMarker, EngineCard,
    EngineStatus, InterruptReason, Mode, OverlayState, OverlayVisualState, PermissionsState,
    PillTone, Point, Proposal, Rect, TaskBrief, TaskPhase, TaskSnapshot,
};
