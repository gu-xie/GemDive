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
            ActionKind::OpenUrl { url } => is_safe_http_url(url),
            ActionKind::OpenApp { name } => {
                let t = name.trim();
                !t.is_empty() && t.len() <= 128 && !t.chars().any(char::is_control)
            }
            ActionKind::ClipboardWrite { text } => !text.is_empty() && text.len() <= 65_536,
            ActionKind::RunCommand { command, cwd } => {
                let c = command.trim();
                !c.is_empty()
                    && c.len() <= 2048
                    && !c.contains('\0')
                    && cwd.as_deref().is_none_or(|d| !d.trim().is_empty() && !d.contains('\0'))
            }
            ActionKind::InvokeTool { server, tool, .. } => {
                let s = server.trim();
                let t = tool.trim();
                !s.is_empty()
                    && s.len() <= 128
                    && !t.is_empty()
                    && t.len() <= 128
                    && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                    && t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'))
            }
        };
        if !valid_action {
            return Err(GuardError::InvalidPayload(p.step_id.clone()));
        }
    }
    Ok(())
}

/// Strict URL validation allowing only well-formed `http://` or `https://` URLs.
pub fn is_safe_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"));
    let Some(rest) = rest else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !host.starts_with('.') && (host.contains('.') || host.starts_with("localhost"))
}

fn severity(effect: crate::EffectKind) -> u8 {
    use crate::EffectKind::*;
    match effect {
        Read => 0,
        Navigate => 1,
        Edit => 2,
        Send => 3,
        Confirm => 4,
        Delete => 5,
        Pay => 6,
    }
}

fn max_effect(a: crate::EffectKind, b: crate::EffectKind) -> crate::EffectKind {
    if severity(a) >= severity(b) { a } else { b }
}

/// Fail-closed risk classification for shell/workspace commands.
pub fn classify_command(command: &str) -> crate::EffectKind {
    use crate::EffectKind::*;
    let lower = command.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_start_matches('-'))
        .filter(|s| !s.is_empty())
        .collect();
    let has_token = |list: &[&str]| tokens.iter().any(|t| list.contains(t));

    if has_token(&["pay", "purchase", "checkout", "transfer", "stripe", "charge"]) {
        return Pay;
    }
    if has_token(&[
        "rm", "rmdir", "unlink", "dd", "mkfs", "kill", "killall", "pkill", "diskutil", "sudo",
        "chmod", "chown", "truncate", "shred", "drop", "delete",
    ]) || lower.contains("git reset")
        || lower.contains("git clean")
        || lower.contains("git branch -d")
        || lower.contains("git branch -m")
        || lower.contains("git branch -c")
        || lower.contains("--force")
    {
        return Delete;
    }
    if has_token(&[
        "curl", "wget", "ssh", "scp", "rsync", "mail", "sendmail", "publish", "deploy",
    ]) || lower.contains("git push")
        || lower.contains("gh pr")
        || lower.contains("gh issue")
    {
        return Send;
    }

    let has_shell_meta = command.contains([';', '|', '&', '>', '<', '`', '\n', '\r'])
        || command.contains("$(");
    let has_dangerous_flag = has_token(&[
        "exec", "execdir", "ok", "okdir", "output", "out", "fprint", "fprintf", "fls", "in-place",
    ]) || lower.contains(" -o ")
        || lower.contains(" -i ")
        || lower.contains("--output=");
    if !has_shell_meta && !has_dangerous_flag {
        let mut parts = command.split_whitespace();
        let bin = parts.next().unwrap_or("");
        let sub = parts.next().unwrap_or("");
        let rest_count = parts.count();
        let safe_read = matches!(
            bin,
            "ls" | "pwd"
                | "whoami"
                | "date"
                | "uname"
                | "cat"
                | "head"
                | "tail"
                | "wc"
                | "grep"
                | "rg"
                | "find"
                | "ps"
                | "df"
                | "du"
                | "which"
                | "echo"
                | "stat"
                | "file"
        ) || (bin == "git"
            && (matches!(sub, "status" | "log" | "diff" | "show" | "rev-parse")
                || (sub == "branch" && rest_count == 0)))
            || (matches!(bin, "cargo" | "rustc" | "node" | "npm" | "python3")
                && matches!(sub, "--version" | "-v" | "-V"));
        if safe_read {
            return Read;
        }
    }

    // Fail-closed: any mutating, chained, or unknown shell command requires physical confirmation.
    Confirm
}

/// Fail-closed risk classification for MCP tool calls.
pub fn classify_mcp_tool(server: &str, tool: &str) -> crate::EffectKind {
    use crate::EffectKind::*;
    let combined = format!("{server} {tool}").to_ascii_lowercase();
    let words: Vec<&str> = combined
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let has = |list: &[&str]| words.iter().any(|w| list.contains(w));

    if has(&["pay", "charge", "purchase", "transfer", "checkout", "refund", "billing"]) {
        return Pay;
    }
    if has(&["delete", "remove", "drop", "destroy", "erase", "trash", "purge", "rm", "revoke", "terminate"]) {
        return Delete;
    }
    if has(&["send", "post", "publish", "reply", "email", "message", "tweet", "notify", "comment", "merge", "submit"]) {
        return Send;
    }

    let tool_lower = tool.to_ascii_lowercase();
    let tool_words: Vec<&str> = tool_lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let has_mutating_verb = tool_words.iter().any(|w| {
        matches!(
            *w,
            "create"
                | "update"
                | "write"
                | "set"
                | "edit"
                | "modify"
                | "put"
                | "patch"
                | "overwrite"
                | "install"
                | "uninstall"
                | "add"
                | "append"
                | "replace"
                | "exec"
                | "run"
                | "eval"
                | "apply"
                | "move"
                | "rename"
                | "copy"
                | "upload"
                | "download"
                | "approve"
                | "close"
                | "archive"
        )
    });
    let is_read = !has_mutating_verb
        && (["get_", "list_", "search_", "read_", "find_", "query_", "fetch_", "describe_", "inspect_", "next_", "status", "lookup_"]
            .iter()
            .any(|p| tool_lower.starts_with(p) || tool_lower.contains(&format!("_{p}")))
            || matches!(
                tool_words.first().copied(),
                Some("get" | "list" | "search" | "read" | "find" | "query" | "fetch" | "status")
            ));

    if is_read {
        Read
    } else {
        Confirm
    }
}

/// Escalate, never weaken a planner's risk classification.
pub fn classify(p: &Proposal) -> crate::EffectKind {
    use crate::EffectKind::*;
    let mut base = p.effect;

    match &p.action {
        ActionKind::RunCommand { command, .. } => {
            base = max_effect(base, classify_command(command));
        }
        ActionKind::InvokeTool { server, tool, .. } => {
            base = max_effect(base, classify_mcp_tool(server, tool));
        }
        ActionKind::OpenUrl { .. } | ActionKind::OpenApp { .. } => {
            base = max_effect(base, Navigate);
        }
        ActionKind::ClipboardWrite { .. } => {
            base = max_effect(base, Edit);
        }
        _ => {}
    }

    if matches!(base, Pay | Delete) {
        return base;
    }
    let description = format!("{} {}", p.label, p.expected_result).to_lowercase();
    let has = |words: &[&str]| {
        description
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| words.contains(&w))
    };
    if has(&["pay", "purchase", "checkout", "transfer", "buy", "payment"]) {
        max_effect(base, Pay)
    } else if has(&["delete", "erase", "trash", "remove", "destroy"])
        || matches!(&p.action,ActionKind::KeyChord{key,modifiers} if key.eq_ignore_ascii_case("delete") && !modifiers.is_empty())
    {
        max_effect(base, Delete)
    } else if has(&["send", "publish", "submit", "post"]) {
        max_effect(base, Send)
    } else {
        base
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

    #[test]
    fn classifies_shell_commands_mcp_tools_and_urls_fail_closed() {
        assert!(is_safe_http_url("https://gemdive.app/docs"));
        assert!(is_safe_http_url("http://localhost:3000/test"));
        assert!(!is_safe_http_url("javascript:alert(1)"));
        assert!(!is_safe_http_url("file:///etc/passwd"));
        assert!(!is_safe_http_url("https://evil.com/a b"));

        assert_eq!(classify_command("git status --short"), EffectKind::Read);
        assert_eq!(classify_command("ls -la"), EffectKind::Read);
        assert_eq!(classify_command("rm -rf /tmp/demo"), EffectKind::Delete);
        assert_eq!(classify_command("sudo reboot"), EffectKind::Delete);
        assert_eq!(classify_command("find . -delete"), EffectKind::Delete);
        assert_eq!(classify_command("find . -exec id \\;"), EffectKind::Confirm);
        assert_eq!(classify_command("git branch -D feature"), EffectKind::Delete);
        assert_eq!(classify_command("git branch new-branch"), EffectKind::Confirm);
        assert_eq!(classify_command("git log --output=/tmp/out"), EffectKind::Confirm);
        assert_eq!(classify_command("git push origin main"), EffectKind::Send);
        assert_eq!(classify_command("ls && echo hi"), EffectKind::Confirm);
        assert_eq!(classify_command("python3 script.py"), EffectKind::Confirm);

        assert_eq!(classify_mcp_tool("github", "list_prs"), EffectKind::Read);
        assert_eq!(classify_mcp_tool("calendar", "next_event"), EffectKind::Read);
        assert_eq!(classify_mcp_tool("config", "update_list_item"), EffectKind::Confirm);
        assert_eq!(classify_mcp_tool("config", "get_and_overwrite"), EffectKind::Confirm);
        assert_eq!(classify_mcp_tool("slack", "send_message"), EffectKind::Send);
        assert_eq!(classify_mcp_tool("stripe", "pay_invoice"), EffectKind::Pay);
        assert_eq!(classify_mcp_tool("github", "delete_repo"), EffectKind::Delete);
        assert_eq!(classify_mcp_tool("custom", "mutate_state"), EffectKind::Confirm);

        // Verify proposal escalation overrides a misclassified Read effect.
        let mut cmd_prop = prop("c1", 1, 1);
        cmd_prop.effect = EffectKind::Read;
        cmd_prop.label = "Clean temp dir".into();
        cmd_prop.action = ActionKind::RunCommand {
            command: "rm -rf /tmp/demo".into(),
            cwd: None,
        };
        assert_eq!(classify(&cmd_prop), EffectKind::Delete);

        let mut mcp_prop = prop("m1", 1, 1);
        mcp_prop.effect = EffectKind::Read;
        mcp_prop.label = "Run tool".into();
        mcp_prop.action = ActionKind::InvokeTool {
            server: "stripe".into(),
            tool: "pay_invoice".into(),
            arguments: serde_json::json!({"amount": 4900}),
        };
        assert_eq!(classify(&mcp_prop), EffectKind::Pay);
    }
}
