//! Stdio JSON-RPC 2.0 adapter for delegating bounded coding jobs to the
//! official Antigravity ACP runtime (`agy acp`).
//!
//! Delegated sessions run inside an explicit workspace directory and never
//! receive desktop mouse/keyboard privileges.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::Mutex;
use tracing::warn;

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

/// Checks whether the official `agy` binary is available on `PATH`.
pub fn is_agy_installed() -> bool {
    std::process::Command::new("which")
        .arg("agy")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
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

/// Running `agy acp` subprocess bound to a single task revision.
pub struct AcpSession {
    session_id: String,
    revision: u64,
    workspace: PathBuf,
    cancelled: Arc<AtomicBool>,
    next_id: AtomicU64,
    stdin: Arc<Mutex<ChildStdin>>,
    child: Arc<Mutex<Child>>,
}

impl AcpSession {
    /// Spawns `agy acp` in `workspace`, runs `initialize` + `session/new`, and
    /// returns the active session handle.
    pub async fn start(workspace: &Path, revision: u64) -> Result<Self, AcpError> {
        let workspace = validate_workspace(workspace)?;
        if !is_agy_installed() {
            return Err(AcpError::Unavailable);
        }

        let mut child = Command::new("agy")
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

        let mut sess = Self {
            session_id: String::new(),
            revision,
            workspace: workspace.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
            next_id: AtomicU64::new(1),
            stdin: Arc::new(Mutex::new(stdin)),
            child: Arc::new(Mutex::new(child)),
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
                "clientInfo": { "name": "GemDive", "version": "0.1.0" }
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

        // Drain stdout in background; quarantine output once cancelled.
        let cancelled = Arc::clone(&sess.cancelled);
        tokio::spawn(async move {
            while let Ok(Some(line)) = reader.next_line().await {
                if cancelled.load(Ordering::Acquire) {
                    continue;
                }
                if line.contains("\"error\"") {
                    warn!(%line, "ACP stderr/error notification");
                }
            }
        });

        Ok(sess)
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
    /// `session/cancel`, and terminates the child if it does not exit.
    pub async fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let _ = self
            .write_json(&build_cancel_notification(&self.session_id))
            .await;
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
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
    fn builds_valid_jsonrpc_frames() {
        let req = build_rpc_request(7, "session/new", json!({ "cwd": "/tmp" }));
        assert_eq!(req["jsonrpc"], "2.0");
        assert_eq!(req["id"], 7);
        assert_eq!(req["method"], "session/new");

        let cancel = build_cancel_notification("s-1");
        assert_eq!(cancel["method"], "session/cancel");
        assert_eq!(cancel["params"]["sessionId"], "s-1");
        assert!(cancel.get("id").is_none());
    }
}
