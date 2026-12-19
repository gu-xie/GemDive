//! Stdio JSON-RPC 2.0 Model Context Protocol (MCP) host for GemDive.
//!
//! Connects to any standard MCP server (`initialize` -> `tools/list` ->
//! `tools/call`) so GemDive can invoke external tools (GitHub, Linear, Slack,
//! Calendar, Postgres, Filesystem, etc.) under GemDive's single-writer reducer
//! and risk-escalated consent sheet.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};
use tracing::warn;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_OUTPUT_CHARS: usize = 8_192;

#[derive(Debug, Error)]
pub enum McpError {
    #[error("MCP server `{0}` not found")]
    ServerNotFound(String),
    #[error("failed to spawn MCP server `{server}`: {reason}")]
    Spawn { server: String, reason: String },
    #[error("MCP I/O error: {0}")]
    Io(String),
    #[error("MCP protocol error: {0}")]
    Protocol(String),
    #[error("MCP request timed out after {0:?}")]
    Timeout(Duration),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// Standard Claude/Cursor/Antigravity-compatible `mcp.json` layout.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpConfigFile {
    #[serde(rename = "mcpServers", default)]
    pub mcp_servers: HashMap<String, McpServerConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpToolInfo {
    pub server: String,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpToolOutput {
    pub is_error: bool,
    pub text: String,
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerSummary {
    pub name: String,
    pub tool_count: usize,
    pub tools: Vec<String>,
}

/// Default config path: `~/.config/gemdive/mcp.json`.
pub fn default_config_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/gemdive/mcp.json"))
}

pub fn load_config_file(path: &Path) -> Result<McpConfigFile, McpError> {
    let raw = std::fs::read_to_string(path).map_err(|e| McpError::Io(e.to_string()))?;
    serde_json::from_str(&raw).map_err(|e| McpError::Protocol(e.to_string()))
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, McpError>>>>>;

struct McpConnection {
    name: String,
    next_id: AtomicU64,
    stdin: Mutex<ChildStdin>,
    pending: PendingMap,
    tools: Mutex<Vec<McpToolInfo>>,
    _child: Mutex<Child>,
}

impl McpConnection {
    async fn spawn(name: String, cfg: &McpServerConfig) -> Result<Arc<Self>, McpError> {
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .envs(&cfg.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| McpError::Spawn {
            server: name.clone(),
            reason: e.to_string(),
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Io("missing child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Io("missing child stdout".into()))?;

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = Arc::clone(&pending);
        let server_name = name.clone();

        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if let Some(id) = v.get("id").and_then(Value::as_u64) {
                    if let Some(tx) = pending_reader.lock().await.remove(&id) {
                        if let Some(err) = v.get("error") {
                            let msg = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("MCP server error")
                                .to_string();
                            let _ = tx.send(Err(McpError::Protocol(msg)));
                        } else {
                            let _ = tx.send(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
                        }
                    }
                }
            }
            // Fail any in-flight waiters if the child exits unexpectedly.
            let mut map = pending_reader.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(McpError::Io(format!(
                    "MCP server `{server_name}` closed stdout"
                ))));
            }
        });

        let conn = Arc::new(Self {
            name,
            next_id: AtomicU64::new(1),
            stdin: Mutex::new(stdin),
            pending,
            tools: Mutex::new(Vec::new()),
            _child: Mutex::new(child),
        });

        // Standard MCP handshake: `initialize` -> `notifications/initialized` -> `tools/list`.
        let _ = conn
            .request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "GemDive",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
                DEFAULT_CALL_TIMEOUT,
            )
            .await?;
        conn.notify("notifications/initialized", json!({})).await?;
        conn.refresh_tools().await?;
        Ok(conn)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&frame).map_err(|e| McpError::Protocol(e.to_string()))?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| McpError::Io(e.to_string()))?;
        stdin.flush().await.map_err(|e| McpError::Io(e.to_string()))
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&frame).map_err(|e| McpError::Protocol(e.to_string()))?;
        line.push('\n');

        {
            let mut stdin = self.stdin.lock().await;
            if let Err(e) = stdin.write_all(line.as_bytes()).await {
                self.pending.lock().await.remove(&id);
                return Err(McpError::Io(e.to_string()));
            }
            if let Err(e) = stdin.flush().await {
                self.pending.lock().await.remove(&id);
                return Err(McpError::Io(e.to_string()));
            }
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(McpError::Io("MCP response channel closed".into())),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(McpError::Timeout(timeout))
            }
        }
    }

    async fn refresh_tools(&self) -> Result<Vec<McpToolInfo>, McpError> {
        let res = self
            .request("tools/list", json!({}), DEFAULT_CALL_TIMEOUT)
            .await?;
        let list = res
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let parsed: Vec<McpToolInfo> = list
            .into_iter()
            .filter_map(|t| {
                let name = t.get("name")?.as_str()?.to_string();
                let description = t
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let input_schema = t
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                Some(McpToolInfo {
                    server: self.name.clone(),
                    name,
                    description,
                    input_schema,
                })
            })
            .collect();
        *self.tools.lock().await = parsed.clone();
        Ok(parsed)
    }

    async fn call_tool(&self, tool: &str, arguments: Value) -> Result<McpToolOutput, McpError> {
        let res = self
            .request(
                "tools/call",
                json!({
                    "name": tool,
                    "arguments": if arguments.is_object() { arguments } else { json!({}) },
                }),
                DEFAULT_CALL_TIMEOUT,
            )
            .await?;
        let is_error = res.get("isError").and_then(Value::as_bool).unwrap_or(false);
        let text = extract_content_text(&res);
        Ok(McpToolOutput {
            is_error,
            text,
            raw: res,
        })
    }
}

fn extract_content_text(result: &Value) -> String {
    let mut out = String::new();
    if let Some(items) = result.get("content").and_then(Value::as_array) {
        for item in items {
            if let Some(t) = item.get("text").and_then(Value::as_str) {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(t);
            }
        }
    }
    if out.is_empty() {
        out = result.to_string();
    }
    if out.chars().count() > MAX_OUTPUT_CHARS {
        let truncated: String = out.chars().take(MAX_OUTPUT_CHARS).collect();
        format!("{truncated}… [truncated]")
    } else {
        out
    }
}

/// Manages one or more connected MCP servers for GemDive.
#[derive(Clone, Default)]
pub struct McpHub {
    servers: Arc<Mutex<HashMap<String, Arc<McpConnection>>>>,
}

impl McpHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn connect_server(
        &self,
        name: impl Into<String>,
        cfg: &McpServerConfig,
    ) -> Result<Vec<McpToolInfo>, McpError> {
        let name = name.into();
        let conn = McpConnection::spawn(name.clone(), cfg).await?;
        let tools = conn.tools.lock().await.clone();
        self.servers.lock().await.insert(name, conn);
        Ok(tools)
    }

    /// Best-effort loader for `~/.config/gemdive/mcp.json`.
    pub async fn load_from_path(&self, path: &Path) -> usize {
        let Ok(cfg) = load_config_file(path) else {
            return 0;
        };
        let mut connected = 0;
        for (name, server) in cfg.mcp_servers {
            if !server.enabled {
                continue;
            }
            match self.connect_server(name.clone(), &server).await {
                Ok(_) => connected += 1,
                Err(err) => warn!(%name, %err, "failed to connect MCP server"),
            }
        }
        connected
    }

    pub async fn load_default(&self) -> usize {
        let Some(path) = default_config_path() else {
            return 0;
        };
        if !path.exists() {
            return 0;
        }
        self.load_from_path(&path).await
    }

    pub async fn list_tools(&self) -> Vec<McpToolInfo> {
        let conns: Vec<Arc<McpConnection>> = self.servers.lock().await.values().cloned().collect();
        let mut all = Vec::new();
        for c in conns {
            all.extend(c.tools.lock().await.clone());
        }
        all.sort_by(|a, b| (&a.server, &a.name).cmp(&(&b.server, &b.name)));
        all
    }

    pub async fn server_summaries(&self) -> Vec<McpServerSummary> {
        let conns: Vec<Arc<McpConnection>> = self.servers.lock().await.values().cloned().collect();
        let mut out = Vec::with_capacity(conns.len());
        for c in conns {
            let tools = c.tools.lock().await;
            out.push(McpServerSummary {
                name: c.name.clone(),
                tool_count: tools.len(),
                tools: tools.iter().map(|t| t.name.clone()).collect(),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    pub async fn call_tool(
        &self,
        server: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<McpToolOutput, McpError> {
        let conn = self
            .servers
            .lock()
            .await
            .get(server)
            .cloned()
            .ok_or_else(|| McpError::ServerNotFound(server.to_string()))?;
        conn.call_tool(tool, arguments).await
    }

    pub async fn disconnect_all(&self) {
        self.servers.lock().await.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stdio_mcp_round_trip_discovers_and_invokes_tools() {
        // Inline Node.js stdio JSON-RPC 2.0 MCP server proving real process IPC.
        let script = r#"
const rl = require('readline').createInterface({ input: process.stdin });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const req = JSON.parse(line);
  if (req.method === 'initialize') {
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: req.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'test-mcp', version: '1.0' } } }) + '\n');
  } else if (req.method === 'tools/list') {
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: req.id, result: { tools: [{ name: 'echo_upper', description: 'Uppercase text', inputSchema: { type: 'object', properties: { text: { type: 'string' } } } }] } }) + '\n');
  } else if (req.method === 'tools/call') {
    const t = String(req.params?.arguments?.text || '').toUpperCase();
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: req.id, result: { content: [{ type: 'text', text: 'ECHO:' + t }] } }) + '\n');
  }
});
"#;
        let hub = McpHub::new();
        let cfg = McpServerConfig {
            command: "node".into(),
            args: vec!["-e".into(), script.into()],
            env: HashMap::new(),
            enabled: true,
        };
        let tools = hub.connect_server("demo", &cfg).await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo_upper");

        let out = hub
            .call_tool("demo", "echo_upper", json!({"text": "gemdive"}))
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.text, "ECHO:GEMDIVE");

        assert!(hub.call_tool("missing", "x", json!({})).await.is_err());
        hub.disconnect_all().await;
    }
}
