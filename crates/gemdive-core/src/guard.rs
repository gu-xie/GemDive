use std::collections::HashSet;

use thiserror::Error;

use crate::state::{ActionKind, Proposal};

/// Maximum ordered steps allowed in one validated action batch (Opensky guard).
pub const MAX_BATCH_STEPS: usize = 8;

/// Pause after the user clicks Allow before re-checking the target patch.
pub const POST_APPROVAL_PAUSE_MS: u64 = 85;

/// Delay before a single second capture if the first post-action frame matched.
/// Never triggers a blind retry of the action itself.
pub const UNCHANGED_FRAME_RETRY_MS: u64 = 120;

/// Maximum post-click settle polling iterations and interval (<= 600 ms total).
pub const CLICK_SETTLE_MAX_STEPS: usize = 6;
pub const CLICK_SETTLE_STEP_MS: u64 = 100;

/// Default mean absolute luminance diff threshold (0..=255) for `patch_matches`.
pub const DEFAULT_PATCH_MAX_DIFF: f64 = 8.0;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GuardError {
    #[error("action batch is empty")]
    EmptyBatch,
    #[error("action batch exceeds maximum of {MAX_BATCH_STEPS} steps (got {0})")]
    BatchTooLarge(usize),
    #[error("step {step_id} has stale epoch {got} (expected {expected})")]
    StaleEpoch {
        step_id: String,
        got: u64,
        expected: u64,
    },
    #[error("step {step_id} has stale revision {got} (expected {expected})")]
    StaleRevision {
        step_id: String,
        got: u64,
        expected: u64,
    },
    #[error("duplicate step_id `{0}` inside batch")]
    DuplicateStepId(String),
    #[error("step `{0}` has non-finite or empty coordinates/text")]
    InvalidPayload(String),
}

/// Step 1 of the 6-step Opensky guard pipeline: validate all 1–8 proposals upfront
/// before issuing any consent sheet or OS event.
pub fn validate_batch(
    batch: &[Proposal],
    expected_epoch: u64,
    expected_revision: u64,
) -> Result<(), GuardError> {
    if batch.is_empty() {
        return Err(GuardError::EmptyBatch);
    }
    if batch.len() > MAX_BATCH_STEPS {
        return Err(GuardError::BatchTooLarge(batch.len()));
    }
    let mut seen = HashSet::with_capacity(batch.len());
    for p in batch {
        if p.step_id.trim().is_empty() {
            return Err(GuardError::InvalidPayload("<empty>".into()));
        }
        if !seen.insert(p.step_id.as_str()) {
            return Err(GuardError::DuplicateStepId(p.step_id.clone()));
        }
        if p.epoch != expected_epoch {
            return Err(GuardError::StaleEpoch {
                step_id: p.step_id.clone(),
                got: p.epoch,
                expected: expected_epoch,
            });
        }
        if p.revision != expected_revision {
            return Err(GuardError::StaleRevision {
                step_id: p.step_id.clone(),
                got: p.revision,
                expected: expected_revision,
            });
        }
        if let Some(r) = p.target {
            if !r.x.is_finite()
                || !r.y.is_finite()
                || !r.width.is_finite()
                || !r.height.is_finite()
                || r.width <= 0.0
                || r.height <= 0.0
            {
                return Err(GuardError::InvalidPayload(p.step_id.clone()));
            }
        }
        let valid_action = match &p.action {
            ActionKind::Move { to }
            | ActionKind::Click { at: to }
            | ActionKind::DoubleClick { at: to } => to.x.is_finite() && to.y.is_finite(),
            ActionKind::TypeText { text } => !text.is_empty() && text.len() <= 4096,
            ActionKind::KeyChord { key, .. } => !key.trim().is_empty(),
            ActionKind::Scroll { .. } => true,
            ActionKind::Wait { ms } => *ms <= 10_000,
        };
        if !valid_action {
            return Err(GuardError::InvalidPayload(p.step_id.clone()));
        }
    }
    Ok(())
}

/// Escalate, never weaken a planner's risk classification.
pub fn classify(p: &Proposal) -> crate::EffectKind {
    use crate::EffectKind::*;
    if matches!(p.effect, Pay | Delete | Confirm) {
        return p.effect;
    }
    let description = format!("{} {}", p.label, p.expected_result).to_lowercase();
    let has = |words: &[&str]| {
        description
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| words.contains(&w))
    };
    if has(&["pay", "purchase", "checkout", "transfer", "buy", "payment"]) {
        Pay
    } else if has(&["delete", "erase", "trash", "remove", "destroy"])
        || matches!(&p.action,ActionKind::KeyChord{key,modifiers} if key.eq_ignore_ascii_case("delete") && !modifiers.is_empty())
    {
        Delete
    } else if has(&["send", "publish", "submit", "post"]) {
        Send
    } else {
        p.effect
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{EffectKind, Point};

    fn prop(id: &str, epoch: u64, rev: u64) -> Proposal {
        Proposal {
            task_id: "t".into(),
            revision: rev,
            epoch,
            step_id: id.into(),
            observation_id: "o".into(),
            label: "Click".into(),
            target: None,
            action: ActionKind::Click {
                at: Point { x: 10.0, y: 20.0 },
            },
            effect: EffectKind::Navigate,
            expected_result: "ok".into(),
        }
    }

    #[test]
    fn risk_can_only_escalate() {
        let mut p = prop("a", 1, 1);
        p.label = "Click Delete".into();
        assert_eq!(classify(&p), crate::EffectKind::Delete);
        p.label = "Submit payment".into();
        assert_eq!(classify(&p), crate::EffectKind::Pay);
        p.effect = crate::EffectKind::Delete;
        p.label = "Continue".into();
        assert_eq!(classify(&p), crate::EffectKind::Delete);
    }

    #[test]
    fn validates_batch_limits_and_uniqueness() {
        assert_eq!(validate_batch(&[], 1, 1), Err(GuardError::EmptyBatch));
        let ok = vec![prop("a", 2, 1), prop("b", 2, 1)];
        assert_eq!(validate_batch(&ok, 2, 1), Ok(()));

        let dup = vec![prop("a", 2, 1), prop("a", 2, 1)];
        assert_eq!(
            validate_batch(&dup, 2, 1),
            Err(GuardError::DuplicateStepId("a".into()))
        );

        let too_many: Vec<_> = (0..9).map(|i| prop(&format!("s{i}"), 1, 1)).collect();
        assert_eq!(
            validate_batch(&too_many, 1, 1),
            Err(GuardError::BatchTooLarge(9))
        );

        let mut bad = prop("nan", 1, 1);
        bad.action = ActionKind::Move {
            to: Point {
                x: f64::NAN,
                y: 0.0,
            },
        };
        assert_eq!(
            validate_batch(&[bad], 1, 1),
            Err(GuardError::InvalidPayload("nan".into()))
        );
    }
}
