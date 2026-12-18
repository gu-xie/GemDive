//! Stdio JSON-RPC 2.0 adapter for delegating bounded coding jobs to the
//! official Antigravity ACP runtime (`agy acp`).
//!
//! Delegated sessions run inside an explicit workspace directory and never
//! receive desktop mouse/keyboard privileges.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, Mutex};

const CANCEL_GRACE_MS: u64 = 2_000;

#[derive(Debug, Error)]
pub enum AcpError {
    #[error("`agy` CLI is not installed or not on PATH")]
    Unavailable,
    #[error("invalid workspace directory: {0}")]
    InvalidWorkspace(String),
    #[error("ACP I/O error: {0}")]
    Io(String),
    #[error("ACP protocol error: {0}")]
    Protocol(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpSessionInfo {
    pub session_id: String,
    pub revision: u64,
    pub workspace: String,
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpEvent {
    Progress(String),
    PermissionRequest { id: String, description: String },
    Error(String),
    CancelPending,
    Cancelled,
    Exited(Option<i32>),
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolves the official `agy` binary from `PATH` or common macOS install
/// locations (GUI `.app` bundles launched from Finder have a minimal `PATH`).
pub fn resolve_agy_binary() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("agy");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    let mut fallbacks: Vec<PathBuf> = vec![
        PathBuf::from("/opt/homebrew/bin/agy"),
        PathBuf::from("/usr/local/bin/agy"),
        PathBuf::from("/Applications/Antigravity.app/Contents/Resources/app/bin/agy"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        fallbacks.insert(0, home.join(".local/bin/agy"));
        fallbacks.push(home.join(".cargo/bin/agy"));
    }
    fallbacks.into_iter().find(|p| is_executable_file(p))
}

/// Checks whether the official `agy` binary is available.
pub fn is_agy_installed() -> bool {
    resolve_agy_binary().is_some()
}

/// Validates and canonicalizes the restricted workspace directory for a child
/// ACP session. Rejects empty paths, missing directories, and filesystem roots.
pub fn validate_workspace(path: &Path) -> Result<PathBuf, AcpError> {
    if path.as_os_str().is_empty() {
        return Err(AcpError::InvalidWorkspace("path is empty".into()));
    }
    let canon = std::fs::canonicalize(path)
        .map_err(|e| AcpError::InvalidWorkspace(format!("{}: {e}", path.display())))?;
    if !canon.is_dir() {
        return Err(AcpError::InvalidWorkspace("not a directory".into()));
    }
    if canon.parent().is_none() {
        return Err(AcpError::InvalidWorkspace("filesystem root is not allowed".into()));
    }
    Ok(canon)
}

pub fn build_rpc_request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

pub fn build_cancel_notification(session_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": { "sessionId": session_id },
    })
}

/// Parses one JSON-RPC line emitted by `agy acp` stdout into a typed `AcpEvent`.
pub fn parse_stdout_event(line: &str) -> Option<AcpEvent> {
    let v: Value = serde_json::from_str(line).ok()?;
    if let Some(msg) = v.pointer("/error/message").and_then(Value::as_str) {
        return Some(AcpEvent::Error(msg.to_string()));
    }
    let method = v.get("method").and_then(Value::as_str)?;
    match method {
        "session/request_permission" => {
            let id = v
                .get("id")
                .map(ToString::to_string)
                .unwrap_or_else(|| "0".into());
            let description = v
                .pointer("/params/title")
                .or_else(|| v.pointer("/params/description"))
                .and_then(Value::as_str)
                .unwrap_or("Permission requested")
                .to_string();
            Some(AcpEvent::PermissionRequest { id, description })
        }
        "session/update" => {
            let text = v
                .pointer("/params/update/content/text")
                .or_else(|| v.pointer("/params/update/status"))
                .or_else(|| v.pointer("/params/update/sessionUpdate"))
                .and_then(Value::as_str)
                .unwrap_or("Working…")
                .to_string();
            Some(AcpEvent::Progress(text))
        }
        _ => None,
    }
}

/// Running `agy acp` subprocess bound to a single task revision.
pub struct AcpSession {
    session_id: String,
    revision: u64,
    workspace: PathBuf,
    cancelled: Arc<AtomicBool>,
    next_id: AtomicU64,
    stdin: Arc<Mutex<ChildStdin>>,
    child: Arc<Mutex<Child>>,
    events_tx: mpsc::UnboundedSender<AcpEvent>,
}

impl AcpSession {
    /// Spawns `agy acp` in `workspace`, runs `initialize` + `session/new`, and
    /// returns the active session handle alongside its typed event stream.
    pub async fn start(
        workspace: &Path,
        revision: u64,
    ) -> Result<(Self, mpsc::UnboundedReceiver<AcpEvent>), AcpError> {
        let workspace = validate_workspace(workspace)?;
        let Some(agy_bin) = resolve_agy_binary() else {
            return Err(AcpError::Unavailable);
        };

        let mut child = Command::new(agy_bin)
            .arg("acp")
            .current_dir(&workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| AcpError::Io(e.to_string()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AcpError::Io("missing stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AcpError::Io("missing stdout".into()))?;

        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let mut sess = Self {
            session_id: String::new(),
            revision,
            workspace: workspace.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
            next_id: AtomicU64::new(1),
            stdin: Arc::new(Mutex::new(stdin)),
            child: Arc::new(Mutex::new(child)),
            events_tx: events_tx.clone(),
        };

        let mut reader = BufReader::new(stdout).lines();

        sess.write_json(&build_rpc_request(
            sess.alloc_id(),
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "desktopInput": false,
                    "externalWrites": false,
                },
                "clientInfo": { "name": "GemDive", "version": "0.1.2" }
            }),
        ))
        .await?;
        let _init_resp = reader
            .next_line()
            .await
            .map_err(|e| AcpError::Io(e.to_string()))?;

        sess.write_json(&build_rpc_request(
            sess.alloc_id(),
            "session/new",
            json!({
                "cwd": workspace.to_string_lossy(),
                "mcpServers": [],
            }),
        ))
        .await?;
        let new_line = reader
            .next_line()
            .await
            .map_err(|e| AcpError::Io(e.to_string()))?
            .ok_or_else(|| AcpError::Protocol("EOF waiting for session/new".into()))?;
        let new_val: Value =
            serde_json::from_str(&new_line).map_err(|e| AcpError::Protocol(e.to_string()))?;
        sess.session_id = new_val
            .pointer("/result/sessionId")
            .and_then(Value::as_str)
            .unwrap_or("acp-session")
            .to_string();

        let cancelled = Arc::clone(&sess.cancelled);
        let child_for_exit = Arc::clone(&sess.child);
        tokio::spawn(async move {
            while let Ok(Some(line)) = reader.next_line().await {
                // Quarantine any late outputs once cancellation has started.
                if cancelled.load(Ordering::Acquire) {
                    continue;
                }
                if let Some(ev) = parse_stdout_event(&line) {
                    let _ = events_tx.send(ev);
                }
            }
            let code = if let Ok(mut guard) = child_for_exit.try_lock() {
                guard.try_wait().ok().flatten().and_then(|s| s.code())
            } else {
                None
            };
            let _ = events_tx.send(AcpEvent::Exited(code));
        });

        Ok((sess, events_rx))
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    async fn write_json(&self, v: &Value) -> Result<(), AcpError> {
        let mut stdin = self.stdin.lock().await;
        let line = format!("{v}\n");
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| AcpError::Io(e.to_string()))?;
        stdin.flush().await.map_err(|e| AcpError::Io(e.to_string()))
    }

    pub async fn send_prompt(&self, prompt: &str) -> Result<(), AcpError> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(AcpError::Protocol("session already cancelled".into()));
        }
        self.write_json(&build_rpc_request(
            self.alloc_id(),
            "session/prompt",
            json!({
                "sessionId": self.session_id,
                "prompt": [{ "type": "text", "text": prompt }],
            }),
        ))
        .await
    }

    /// Marks the session cancelled (quarantining late outputs), sends
    /// `session/cancel`, waits up to 2 s for clean exit, then terminates the child.
    pub async fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let _ = self.events_tx.send(AcpEvent::CancelPending);
        let _ = self
            .write_json(&build_cancel_notification(&self.session_id))
            .await;
        let mut child = self.child.lock().await;
        if tokio::time::timeout(Duration::from_millis(CANCEL_GRACE_MS), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
        }
        let _ = self.events_tx.send(AcpEvent::Cancelled);
    }

    pub fn info(&self) -> AcpSessionInfo {
        AcpSessionInfo {
            session_id: self.session_id.clone(),
            revision: self.revision,
            workspace: self.workspace.to_string_lossy().into_owned(),
            cancelled: self.cancelled.load(Ordering::Acquire),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_root_workspace() {
        assert!(validate_workspace(Path::new("")).is_err());
        assert!(validate_workspace(Path::new("/")).is_err());
        assert!(validate_workspace(&std::env::temp_dir()).is_ok());
    }

    #[test]
    fn builds_and_parses_jsonrpc_frames() {
        let req = build_rpc_request(7, "session/new", json!({ "cwd": "/tmp" }));
        assert_eq!(req["jsonrpc"], "2.0");
        assert_eq!(req["id"], 7);
        assert_eq!(req["method"], "session/new");

        let cancel = build_cancel_notification("s-1");
        assert_eq!(cancel["method"], "session/cancel");
        assert_eq!(cancel["params"]["sessionId"], "s-1");
        assert!(cancel.get("id").is_none());

        assert_eq!(
            parse_stdout_event(&json!({
                "method": "session/update",
                "params": { "update": { "status": "Running tests" } }
            })
            .to_string()),
            Some(AcpEvent::Progress("Running tests".into()))
        );
        assert_eq!(
            parse_stdout_event(&json!({
                "id": 3,
                "method": "session/request_permission",
                "params": { "title": "Write parser.rs" }
            })
            .to_string()),
            Some(AcpEvent::PermissionRequest {
                id: "3".into(),
                description: "Write parser.rs".into(),
            })
        );
    }
}
