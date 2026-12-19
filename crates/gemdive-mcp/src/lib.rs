//! Stdio + Streamable HTTP JSON-RPC 2.0 Model Context Protocol (MCP) host for GemDive.
//!
//! Connects to both local stdio MCP servers (`command` + `args`) and remote or
//! local Streamable HTTP MCP servers (`url` + optional `headers`) via the
//! standard handshake (`initialize` -> `notifications/initialized` -> `tools/list`
//! -> `tools/call`), under GemDive's single-writer reducer and risk-escalated
//! consent sheet.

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
const MAX_HTTP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum McpError {
    #[error("MCP server `{0}` not found")]
    ServerNotFound(String),
    #[error("failed to spawn MCP server `{server}`: {reason}")]
    Spawn { server: String, reason: String },
    #[error("invalid MCP server configuration for `{server}`: {reason}")]
    InvalidConfig { server: String, reason: String },
    #[error("MCP I/O error: {0}")]
    Io(String),
    #[error("MCP protocol error: {0}")]
    Protocol(String),
    #[error("MCP request timed out after {0:?}")]
    Timeout(Duration),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Optional Streamable HTTP JSON-RPC 2.0 endpoint (`http://` or `https://`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional HTTP headers for Streamable HTTP MCP servers.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            args: Vec::new(),
            env: HashMap::new(),
            url: None,
            headers: HashMap::new(),
            enabled: true,
        }
    }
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
    pub transport: String,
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

struct StdioTransport {
    stdin: Mutex<ChildStdin>,
    pending: PendingMap,
    _child: Mutex<Child>,
}

struct HttpTransport {
    url: String,
    headers: HashMap<String, String>,
    client: reqwest::Client,
    session_id: Mutex<Option<String>>,
}

enum Transport {
    Stdio(StdioTransport),
    Http(HttpTransport),
}

struct McpConnection {
    name: String,
    next_id: AtomicU64,
    transport: Transport,
    tools: Mutex<Vec<McpToolInfo>>,
}

fn parse_jsonrpc_envelope(v: &Value) -> Result<Value, McpError> {
    if let Some(err) = v.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("MCP server error")
            .to_string();
        return Err(McpError::Protocol(msg));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

fn is_valid_http_mcp_url(url: &str) -> bool {
    if url.len() > 2048 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !host.starts_with('.') && (host.contains('.') || host.starts_with("localhost") || host.starts_with("127.0.0.1") || host.starts_with("[::1]"))
}

/// Attempts to extract a JSON-RPC result envelope from a buffered `text/event-stream`
/// payload, joining multi-line `data:` blocks per the SSE specification.
fn try_extract_sse_result(buf: &str, expected_id: u64, eof: bool) -> Result<Option<Value>, McpError> {
    let mut last_match: Option<Value> = None;
    let normalized = buf.replace("\r\n", "\n");
    let blocks: Vec<&str> = normalized.split("\n\n").collect();
    let complete_count = if eof { blocks.len() } else { blocks.len().saturating_sub(1) };

    for block in &blocks[..complete_count] {
        let mut data_lines = Vec::new();
        for line in block.lines() {
            if let Some(d) = line.strip_prefix("data:") {
                data_lines.push(d.trim_start());
            }
        }
        if data_lines.is_empty() {
            continue;
        }
        let payload = data_lines.join("\n");
        let trimmed = payload.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if v.get("id").and_then(Value::as_u64) == Some(expected_id) {
            return parse_jsonrpc_envelope(&v).map(Some);
        }
        if v.get("result").is_some() || v.get("error").is_some() {
            last_match = Some(v);
        }
    }
    if eof {
        match last_match {
            Some(v) => parse_jsonrpc_envelope(&v).map(Some),
            None => Err(McpError::Protocol(
                "SSE response contained no JSON-RPC result frame".into(),
            )),
        }
    } else {
        Ok(None)
    }
}

/// Parses either a direct JSON-RPC response body or a `text/event-stream` SSE
/// response containing `data: { ... }` JSON-RPC frames.
fn parse_http_rpc_body(content_type: &str, body: &str, expected_id: u64) -> Result<Value, McpError> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(Value::Null);
    }
    let is_sse = content_type.to_ascii_lowercase().contains("text/event-stream")
        || trimmed.starts_with("event:")
        || trimmed.starts_with("data:");
    if !is_sse {
        let v: Value =
            serde_json::from_str(trimmed).map_err(|e| McpError::Protocol(e.to_string()))?;
        return parse_jsonrpc_envelope(&v);
    }
    try_extract_sse_result(body, expected_id, true)?
        .ok_or_else(|| McpError::Protocol("SSE response contained no JSON-RPC result frame".into()))
}

impl McpConnection {
    async fn connect(name: String, cfg: &McpServerConfig) -> Result<Arc<Self>, McpError> {
        let conn = if let Some(url) = cfg
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Self::connect_http(name, url, &cfg.headers)?
        } else if !cfg.command.trim().is_empty() {
            Self::spawn_stdio(name, cfg).await?
        } else {
            return Err(McpError::InvalidConfig {
                server: name,
                reason: "specify either `command` (stdio) or `url` (Streamable HTTP)".into(),
            });
        };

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

    fn connect_http(
        name: String,
        url: &str,
        headers: &HashMap<String, String>,
    ) -> Result<Arc<Self>, McpError> {
        if !is_valid_http_mcp_url(url) {
            return Err(McpError::InvalidConfig {
                server: name,
                reason: "HTTP MCP url must be a valid http:// or https:// URL with a host".into(),
            });
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(DEFAULT_CALL_TIMEOUT)
            .build()
            .map_err(|e| McpError::Io(e.to_string()))?;
        Ok(Arc::new(Self {
            name,
            next_id: AtomicU64::new(1),
            transport: Transport::Http(HttpTransport {
                url: url.to_string(),
                headers: headers.clone(),
                client,
                session_id: Mutex::new(None),
            }),
            tools: Mutex::new(Vec::new()),
        }))
    }

    async fn spawn_stdio(name: String, cfg: &McpServerConfig) -> Result<Arc<Self>, McpError> {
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
                        let _ = tx.send(parse_jsonrpc_envelope(&v));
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

        Ok(Arc::new(Self {
            name,
            next_id: AtomicU64::new(1),
            transport: Transport::Stdio(StdioTransport {
                stdin: Mutex::new(stdin),
                pending,
                _child: Mutex::new(child),
            }),
            tools: Mutex::new(Vec::new()),
        }))
    }

    fn transport_kind(&self) -> &'static str {
        match self.transport {
            Transport::Stdio(_) => "stdio",
            Transport::Http(_) => "http",
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        match &self.transport {
            Transport::Stdio(s) => {
                let mut line =
                    serde_json::to_string(&frame).map_err(|e| McpError::Protocol(e.to_string()))?;
                line.push('\n');
                let mut stdin = s.stdin.lock().await;
                stdin
                    .write_all(line.as_bytes())
                    .await
                    .map_err(|e| McpError::Io(e.to_string()))?;
                stdin.flush().await.map_err(|e| McpError::Io(e.to_string()))
            }
            Transport::Http(h) => {
                let mut req = h
                    .client
                    .post(&h.url)
                    .timeout(DEFAULT_CALL_TIMEOUT)
                    .header("Content-Type", "application/json")
                    .header("Accept", "application/json, text/event-stream");
                for (k, v) in &h.headers {
                    if k.eq_ignore_ascii_case("content-type") || k.eq_ignore_ascii_case("accept") {
                        continue;
                    }
                    req = req.header(k, v);
                }
                if let Some(sid) = h.session_id.lock().await.clone() {
                    req = req.header("Mcp-Session-Id", sid);
                }
                let resp = req.json(&frame).send().await.map_err(|e| {
                    if e.is_timeout() {
                        McpError::Timeout(DEFAULT_CALL_TIMEOUT)
                    } else {
                        McpError::Io(e.to_string())
                    }
                })?;
                if let Some(sid) = resp
                    .headers()
                    .get("mcp-session-id")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    *h.session_id.lock().await = Some(sid.to_string());
                }
                if !resp.status().is_success() && resp.status().as_u16() != 202 {
                    return Err(McpError::Protocol(format!(
                        "HTTP MCP notify `{method}` failed with {}",
                        resp.status()
                    )));
                }
                Ok(())
            }
        }
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        match &self.transport {
            Transport::Stdio(s) => {
                let (tx, rx) = oneshot::channel();
                s.pending.lock().await.insert(id, tx);

                let mut line =
                    serde_json::to_string(&frame).map_err(|e| McpError::Protocol(e.to_string()))?;
                line.push('\n');

                {
                    let mut stdin = s.stdin.lock().await;
                    if let Err(e) = stdin.write_all(line.as_bytes()).await {
                        s.pending.lock().await.remove(&id);
                        return Err(McpError::Io(e.to_string()));
                    }
                    if let Err(e) = stdin.flush().await {
                        s.pending.lock().await.remove(&id);
                        return Err(McpError::Io(e.to_string()));
                    }
                }

                match tokio::time::timeout(timeout, rx).await {
                    Ok(Ok(res)) => res,
                    Ok(Err(_)) => Err(McpError::Io("MCP response channel closed".into())),
                    Err(_) => {
                        s.pending.lock().await.remove(&id);
                        Err(McpError::Timeout(timeout))
                    }
                }
            }
            Transport::Http(h) => {
                let mut req = h
                    .client
                    .post(&h.url)
                    .timeout(timeout)
                    .header("Content-Type", "application/json")
                    .header("Accept", "application/json, text/event-stream");
                for (k, v) in &h.headers {
                    if k.eq_ignore_ascii_case("content-type") || k.eq_ignore_ascii_case("accept") {
                        continue;
                    }
                    req = req.header(k, v);
                }
                if let Some(sid) = h.session_id.lock().await.clone() {
                    req = req.header("Mcp-Session-Id", sid);
                }
                let mut resp = req
                    .json(&frame)
                    .send()
                    .await
                    .map_err(|e| {
                        if e.is_timeout() {
                            McpError::Timeout(timeout)
                        } else {
                            McpError::Io(e.to_string())
                        }
                    })?;
                if let Some(sid) = resp
                    .headers()
                    .get("mcp-session-id")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    *h.session_id.lock().await = Some(sid.to_string());
                }
                let status = resp.status();
                let content_type = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                let is_sse = content_type.to_ascii_lowercase().contains("text/event-stream");
                let mut raw = Vec::new();
                let deadline = tokio::time::Instant::now() + timeout;
                loop {
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        return Err(McpError::Timeout(timeout));
                    }
                    let chunk = tokio::time::timeout(remaining, resp.chunk())
                        .await
                        .map_err(|_| McpError::Timeout(timeout))?
                        .map_err(|e| {
                            if e.is_timeout() {
                                McpError::Timeout(timeout)
                            } else {
                                McpError::Io(e.to_string())
                            }
                        })?;
                    let Some(bytes) = chunk else {
                        break;
                    };
                    if raw.len().saturating_add(bytes.len()) > MAX_HTTP_RESPONSE_BYTES {
                        return Err(McpError::Protocol("HTTP MCP response exceeded 4 MiB limit".into()));
                    }
                    raw.extend_from_slice(&bytes);
                    // Return immediately for keep-alive SSE streams as soon as the
                    // matching JSON-RPC id event completes.
                    if is_sse && status.is_success() {
                        let text_so_far = String::from_utf8_lossy(&raw);
                        if let Some(val) = try_extract_sse_result(&text_so_far, id, false)? {
                            return Ok(val);
                        }
                    }
                }
                let text = String::from_utf8_lossy(&raw);
                if !status.is_success() {
                    return Err(McpError::Protocol(format!("HTTP {status}: {text}")));
                }
                parse_http_rpc_body(&content_type, &text, id)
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

/// Manages one or more connected stdio or Streamable HTTP MCP servers for GemDive.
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
        let conn = McpConnection::connect(name.clone(), cfg).await?;
        let tools = conn.tools.lock().await.clone();
        self.servers.lock().await.insert(name, conn);
        Ok(tools)
    }

    pub async fn remove_server(&self, name: &str) -> bool {
        self.servers.lock().await.remove(name).is_some()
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

    pub async fn reload_default(&self) -> usize {
        self.disconnect_all().await;
        self.load_default().await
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
                transport: c.transport_kind().to_string(),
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn stdio_mcp_round_trip_discovers_and_invokes_tools() {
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
            ..Default::default()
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

        let summaries = hub.server_summaries().await;
        assert_eq!(summaries[0].transport, "stdio");

        assert!(hub.call_tool("missing", "x", json!({})).await.is_err());
        hub.disconnect_all().await;
    }

    #[tokio::test]
    async fn streamable_http_mcp_supports_json_sse_and_session_id() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let has_session = req.to_ascii_lowercase().contains("mcp-session-id: sess-42");
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                    let Ok(v) = serde_json::from_str::<Value>(body) else {
                        return;
                    };
                    let method = v.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = v.get("id").and_then(Value::as_u64);
                    let (ct, resp_body, extra_hdr) = match method {
                        "initialize" => (
                            "application/json",
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2024-11-05",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "http-mcp", "version": "1.0" }
                                }
                            })
                            .to_string(),
                            "Mcp-Session-Id: sess-42\r\n",
                        ),
                        "notifications/initialized" => ("application/json", String::new(), ""),
                        "tools/list" => (
                            "text/event-stream",
                            format!(
                                "event: message\ndata: {}\n\n",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "tools": [{
                                            "name": "list_issues",
                                            "description": "List open Linear issues",
                                            "inputSchema": {
                                                "type": "object",
                                                "properties": { "team": { "type": "string" } }
                                            }
                                        }]
                                    }
                                })
                            ),
                            "",
                        ),
                        "tools/call" => {
                            let team = v
                                .pointer("/params/arguments/team")
                                .and_then(Value::as_str)
                                .unwrap_or("ENG");
                            (
                                "text/event-stream",
                                format!(
                                    "event: message\ndata: {}\n\n",
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": {
                                            "content": [{
                                                "type": "text",
                                                "text": format!("session={has_session};team={team};issues=2")
                                            }]
                                        }
                                    })
                                ),
                                "",
                            )
                        }
                        _ => ("application/json", "{}".into(), ""),
                    };
                    let http = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(http.as_bytes()).await;
                });
            }
        });

        let hub = McpHub::new();
        let cfg = McpServerConfig {
            url: Some(format!("http://{addr}/mcp")),
            ..Default::default()
        };
        let tools = hub.connect_server("linear", &cfg).await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "list_issues");

        let out = hub
            .call_tool("linear", "list_issues", json!({ "team": "CORE" }))
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.text, "session=true;team=CORE;issues=2");

        let summaries = hub.server_summaries().await;
        assert_eq!(summaries[0].transport, "http");
        hub.disconnect_all().await;
    }
}
