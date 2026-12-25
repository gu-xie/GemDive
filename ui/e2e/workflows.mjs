#!/usr/bin/env node
/**
 * GemDive Compound Workflows, Memory, Skills & Streamable HTTP MCP E2E Suite
 *
 * Exercises the full 10x capability upgrade end-to-end against the real Rust
 * `gemdive-sim` runtime, a real Streamable HTTP + SSE MCP server (with
 * `Mcp-Session-Id`), the unmodified production Vite UI (`dock.html`,
 * `overlay.html`, `consent.html`), and `docs/arena.html`:
 *   1. Streamable HTTP MCP + Dynamic Native Tool Promotion (`mcp__linear__list_issues`)
 *   2. Atomic 4-Step `execute_batch` + Mid-Batch Send Consent + Tail Drain
 *   3. Parameterized `skills` / `run_skill` + Adversarial `rm -rf` Escalation & Tail Cancel
 *   4. Persistent Secret-Scrubbed `memory` (Save/Recall + API Key / PAT Rejection)
 *   5. On-Device `read_screen_text` OCR + Talk-Mode Privacy Enforcement
 *   6. Cancellable Runaway Shell Command (`sleep 30` Killed Immediately on `Esc`)
 *
 * Usage:
 *   node ui/e2e/workflows.mjs --fast
 *   node ui/e2e/workflows.mjs --record /path/to/workflows-evidence.mp4
 */

import assert from "node:assert/strict";
import http from "node:http";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, "../..");

function parseArgs(argv) {
  let recordPath = null;
  let fast = false;
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--record" && argv[i + 1]) recordPath = resolve(argv[++i]);
    else if (argv[i] === "--fast") fast = true;
  }
  return { recordPath, fast };
}

function findChrome() {
  const candidates = [
    process.env.CHROME_BIN,
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
  ].filter(Boolean);
  for (const bin of candidates) {
    if (existsSync(bin)) return bin;
  }
  throw new Error("Could not find Chrome/Chromium binary. Set CHROME_BIN.");
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function waitFor(fn, { timeoutMs = 8000, intervalMs = 40, label = "condition" } = {}) {
  const deadline = Date.now() + timeoutMs;
  let lastErr = null;
  while (Date.now() < deadline) {
    try {
      const val = await fn();
      if (val) return val;
    } catch (err) {
      lastErr = err;
    }
    await sleep(intervalMs);
  }
  throw new Error(`Timed out waiting for ${label}${lastErr ? `: ${lastErr.message}` : ""}`);
}

/**
 * Starts a real Streamable HTTP JSON-RPC 2.0 MCP server supporting
 * `Mcp-Session-Id` and `text/event-stream` SSE responses.
 */
async function startHttpMcpServer() {
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      let msg;
      try {
        msg = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      } catch {
        res.writeHead(400);
        res.end("bad json");
        return;
      }
      const { id, method, params } = msg;
      if (method === "initialize") {
        res.writeHead(200, {
          "Content-Type": "application/json",
          "Mcp-Session-Id": "linear-http-session-99",
        });
        res.end(
          JSON.stringify({
            jsonrpc: "2.0",
            id,
            result: {
              protocolVersion: "2024-11-05",
              capabilities: { tools: {} },
              serverInfo: { name: "linear-http-mcp", version: "1.0.0" },
            },
          }),
        );
        return;
      }
      if (method === "notifications/initialized") {
        res.writeHead(202);
        res.end();
        return;
      }
      if (method === "tools/list") {
        res.writeHead(200, { "Content-Type": "text/event-stream" });
        const payload = {
          jsonrpc: "2.0",
          id,
          result: {
            tools: [
              {
                name: "list_issues",
                description: "List active Linear issues for a team",
                inputSchema: {
                  type: "object",
                  properties: { team: { type: "string" } },
                },
              },
              {
                name: "send_comment",
                description: "Post a comment to a Linear issue",
                inputSchema: {
                  type: "object",
                  properties: {
                    issue: { type: "string" },
                    body: { type: "string" },
                  },
                  required: ["issue", "body"],
                },
              },
            ],
          },
        };
        res.end(`event: message\ndata: ${JSON.stringify(payload)}\n\n`);
        return;
      }
      if (method === "tools/call") {
        const hasSid = req.headers["mcp-session-id"] === "linear-http-session-99";
        const tool = params?.name;
        const args = params?.arguments || {};
        let text = "ok";
        if (tool === "list_issues") {
          text = `[session:${hasSid}] LIN-201: Atomic execute_batch · LIN-202: Streamable HTTP MCP (team=${args.team || "ENG"})`;
        } else if (tool === "send_comment") {
          text = `Comment posted to ${args.issue || "LIN-201"}: "${args.body || ""}"`;
        }
        res.writeHead(200, { "Content-Type": "text/event-stream" });
        res.end(
          `event: message\ndata: ${JSON.stringify({
            jsonrpc: "2.0",
            id,
            result: { content: [{ type: "text", text }] },
          })}\n\n`,
        );
        return;
      }
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ jsonrpc: "2.0", id, result: {} }));
    });
  });

  await new Promise((resolveListen) => server.listen(0, "127.0.0.1", resolveListen));
  const { port } = server.address();
  return {
    url: `http://127.0.0.1:${port}/mcp`,
    close: () => server.close(),
  };
}

class CdpClient {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(typeof ev.data === "string" ? ev.data : ev.data.toString());
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(msg.error.message || JSON.stringify(msg.error)));
        else resolve(msg.result);
      }
    });
  }

  static async connect(wsUrl) {
    const ws = new WebSocket(wsUrl);
    await new Promise((resolve, reject) => {
      ws.addEventListener("open", resolve, { once: true });
      ws.addEventListener("error", (e) => reject(new Error(`WS error: ${e.message || e}`)), { once: true });
    });
    return new CdpClient(ws);
  }

  send(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval(expression) {
    const res = await this.send("Runtime.evaluate", {
      expression,
      returnByValue: true,
      awaitPromise: true,
    });
    if (res.exceptionDetails) {
      throw new Error(
        `Page eval failed: ${res.exceptionDetails.exception?.description || res.exceptionDetails.text}`,
      );
    }
    return res.result?.value;
  }

  close() {
    try {
      this.ws.close();
    } catch {}
  }
}

function findSimBinary() {
  const candidates = [
    process.env.GEMDIVE_SIM_BIN,
    process.env.CARGO_TARGET_DIR && join(process.env.CARGO_TARGET_DIR, "debug/gemdive-sim"),
    process.env.CARGO_TARGET_DIR && join(process.env.CARGO_TARGET_DIR, "release/gemdive-sim"),
    join(REPO_ROOT, "target/debug/gemdive-sim"),
    join(REPO_ROOT, "target/release/gemdive-sim"),
  ].filter(Boolean);
  for (const bin of candidates) {
    if (existsSync(bin)) return bin;
  }
  const built = spawnSync("cargo", ["build", "-p", "gemdive-sim"], {
    cwd: REPO_ROOT,
    stdio: "inherit",
  });
  if (built.status !== 0) throw new Error("Failed to build gemdive-sim");
  const meta = spawnSync("cargo", ["metadata", "--format-version=1", "--no-deps"], {
    cwd: REPO_ROOT,
    encoding: "utf8",
  });
  if (meta.status === 0) {
    const targetDir = JSON.parse(meta.stdout).target_directory;
    const bin = join(targetDir, "debug/gemdive-sim");
    if (existsSync(bin)) return bin;
  }
  return join(REPO_ROOT, "target/debug/gemdive-sim");
}

async function startSimServer({ fast }) {
  const bin = findSimBinary();
  const simArgs = ["--port", "0", "--repo-root", REPO_ROOT];
  if (fast) simArgs.push("--no-glide");
  const child = spawn(bin, simArgs, {
    cwd: REPO_ROOT,
    stdio: ["ignore", "pipe", "inherit"],
  });

  let stdoutBuf = "";
  const baseUrl = await new Promise((resolveReady, rejectReady) => {
    const timer = setTimeout(() => rejectReady(new Error("gemdive-sim startup timeout")), 15_000);
    child.stdout.on("data", (chunk) => {
      stdoutBuf += chunk.toString();
      const m = stdoutBuf.match(/GEMDIVE_SIM_READY\s+(http:\/\/127\.0\.0\.1:\d+)/);
      if (m) {
        clearTimeout(timer);
        resolveReady(m[1]);
      }
    });
    child.on("exit", (code) => {
      clearTimeout(timer);
      rejectReady(new Error(`gemdive-sim exited early with code ${code}`));
    });
  });

  return { child, baseUrl };
}

async function startChrome(url) {
  const chromeBin = findChrome();
  const userDataDir = join(tmpdir(), `gemdive-wf-chrome-${process.pid}-${Date.now()}`);
  mkdirSync(userDataDir, { recursive: true });

  const child = spawn(
    chromeBin,
    [
      "--headless=new",
      "--disable-gpu",
      "--no-sandbox",
      "--disable-dev-shm-usage",
      "--remote-debugging-port=0",
      `--user-data-dir=${userDataDir}`,
      "--window-size=1280,848",
      "--hide-scrollbars",
      url,
    ],
    { stdio: ["ignore", "pipe", "pipe"] },
  );

  let stderrBuf = "";
  const wsBrowserUrl = await new Promise((resolveUrl, rejectUrl) => {
    const timer = setTimeout(() => rejectUrl(new Error(`Chrome timeout. stderr:\n${stderrBuf}`)), 30_000);
    child.stderr.on("data", (chunk) => {
      stderrBuf += chunk.toString();
      const match = stderrBuf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (match) {
        clearTimeout(timer);
        resolveUrl(match[1]);
      }
    });
    child.on("exit", (code) => {
      clearTimeout(timer);
      rejectUrl(new Error(`Chrome exited early (${code}):\n${stderrBuf}`));
    });
  });

  const debugPort = new URL(wsBrowserUrl).port;
  const pageTarget = await waitFor(
    async () => {
      const res = await fetch(`http://127.0.0.1:${debugPort}/json/list`);
      const list = await res.json();
      return list.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
    },
    { label: "Chrome page target" },
  );

  const cdp = await CdpClient.connect(pageTarget.webSocketDebuggerUrl);
  await cdp.send("Page.enable");
  await cdp.send("Runtime.enable");
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 848,
    deviceScaleFactor: 1,
    mobile: false,
  });

  return {
    cdp,
    cleanup() {
      cdp.close();
      try {
        child.kill("SIGTERM");
      } catch {}
      try {
        rmSync(userDataDir, { recursive: true, force: true });
      } catch {}
    },
  };
}

class FrameRecorder {
  constructor(cdp, outPath) {
    this.cdp = cdp;
    this.outPath = outPath;
    this.dir = join(tmpdir(), `gemdive-wf-frames-${process.pid}-${Date.now()}`);
    mkdirSync(this.dir, { recursive: true });
    this.frameCount = 0;
    this.running = false;
    this.loopPromise = null;
  }

  start() {
    this.running = true;
    this.loopPromise = (async () => {
      while (this.running) {
        const t0 = Date.now();
        try {
          const { data } = await this.cdp.send("Page.captureScreenshot", {
            format: "jpeg",
            quality: 85,
          });
          const idx = String(this.frameCount++).padStart(5, "0");
          writeFileSync(join(this.dir, `frame-${idx}.jpg`), Buffer.from(data, "base64"));
        } catch {
          if (!this.running) break;
        }
        const elapsed = Date.now() - t0;
        if (elapsed < 95) await sleep(95 - elapsed);
      }
    })();
  }

  async stopAndEncode() {
    this.running = false;
    if (this.loopPromise) await this.loopPromise;
    if (this.frameCount === 0) throw new Error("No video frames captured");
    mkdirSync(dirname(this.outPath), { recursive: true });
    const ff = spawnSync(
      "ffmpeg",
      [
        "-y",
        "-framerate",
        "10",
        "-i",
        join(this.dir, "frame-%05d.jpg"),
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-movflags",
        "+faststart",
        this.outPath,
      ],
      { stdio: "pipe", encoding: "utf8" },
    );
    rmSync(this.dir, { recursive: true, force: true });
    if (ff.status !== 0) {
      throw new Error(`ffmpeg failed: ${ff.stderr}`);
    }
    return this.frameCount;
  }
}

async function api(baseUrl, path, body = undefined) {
  const res = await fetch(`${baseUrl}${path}`, {
    method: body === undefined ? "GET" : "POST",
    headers: body === undefined ? {} : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return res.json();
}

async function main() {
  const { recordPath, fast } = parseArgs(process.argv.slice(2));
  const pace = async (ms) => {
    if (!fast) await sleep(ms);
  };

  const [httpMcp, sim] = await Promise.all([
    startHttpMcpServer(),
    startSimServer({ fast }),
  ]);
  const browser = await startChrome(`${sim.baseUrl}/`);
  const { cdp } = browser;
  let recorder = null;

  try {
    await waitFor(
      () =>
        cdp.eval(`Boolean(
          window.__gemdiveWorkbench &&
          window.__workbenchSseReady &&
          document.getElementById("arenaFrame")?.contentDocument?.querySelector("main button.target") &&
          document.getElementById("dockFrame")?.contentWindow?.__TAURI_SIM_SNAPSHOT_SEEN__ &&
          document.getElementById("overlayFrame")?.contentWindow?.__TAURI_SIM_SNAPSHOT_SEEN__ &&
          document.getElementById("consentFrame")?.contentWindow?.__TAURI_SIM_SNAPSHOT_SEEN__
        )`),
      { label: "real Vite UI frames mounted" },
    );

    const scenarios = [
      { id: "http_mcp_promotion", label: "1. Streamable HTTP MCP + Native Tool Promotion" },
      { id: "atomic_batch", label: "2. Atomic 4-Step Batch + Mid-Batch Consent" },
      { id: "skills_guard", label: "3. Parameterized Skill + rm -rf Tail Cancel" },
      { id: "memory_guard", label: "4. Persistent Secret-Scrubbed Memory" },
      { id: "ocr_privacy", label: "5. Local OCR + Talk Privacy Gate" },
      { id: "cancellable_shell", label: "6. Cancellable Shell Killed on Esc" },
    ];
    await cdp.eval(`
      window.__gemdiveWorkbench.setTitle("GemDive · Compound Workflows, Skills, Memory & HTTP MCP");
      window.__gemdiveWorkbench.setDstSummary("Streamable HTTP+SSE MCP · Atomic Batch · Skills/Memory · 15 DST Invariants");
      window.__gemdiveWorkbench.setScenarios(${JSON.stringify(scenarios)});
    `);

    if (recordPath) {
      recorder = new FrameRecorder(cdp, recordPath);
      recorder.start();
    }

    // Start Do session & approve task via real dock UI.
    await api(sim.baseUrl, "/api/sim/mode", { mode: "do" });
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf-prop",
      name: "propose_task",
      arguments: {
        goal: "Run compound workflows, HTTP MCP, skills & memory",
        allowed_apps: ["Linear", "GemDive Arena", "Terminal"],
        prohibited: ["delete"],
        success_check: "All workflow scenarios verified",
      },
      wait: false,
    });
    await waitFor(
      () =>
        cdp.eval(`!document.getElementById("dockFrame").contentDocument.getElementById("briefCard").hidden`),
      { label: "Approve button visible in dock" },
    );
    await pace(500);
    await cdp.eval(`document.getElementById("dockFrame").contentDocument.getElementById("briefApproveBtn").click()`);
    const propRes = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "wf-prop" });
    assert.equal(propRes.result?.ok, true);

    // =========================================================================
    // SCENARIO 1: Streamable HTTP MCP + Dynamic Native Tool Promotion
    // =========================================================================
    console.log("Running Workflow 1: Streamable HTTP MCP + Dynamic Native Tool Promotion...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "http_mcp_promotion",
      status: "running",
      detail: "Connecting Streamable HTTP+SSE MCP & calling mcp__linear__list_issues directly",
    });

    const conn = await api(sim.baseUrl, "/api/sim/connect_mcp", {
      name: "linear",
      url: httpMcp.url,
    });
    assert.equal(conn.ok, true);
    assert.equal(conn.transport, "http");
    assert.equal(conn.tools, 2);

    const liveTools = await api(sim.baseUrl, "/api/sim/live_tools");
    assert(
      liveTools.tools.some((t) => t.name === "mcp__linear__list_issues"),
      "Expected mcp__linear__list_issues promoted into Live tool declarations",
    );

    const directRes = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf1-direct",
      name: "mcp__linear__list_issues",
      arguments: { team: "CORE" },
      wait: true,
    });
    assert.equal(directRes.result?.ok, true);
    assert(directRes.result?.output?.text?.includes("[session:true]"));
    assert(directRes.result?.output?.text?.includes("LIN-201"));
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "http_mcp_promotion",
      status: "passed",
      detail: "Streamable HTTP+SSE MCP promoted & invoked directly as mcp__linear__list_issues",
    });
    console.log("  PASS Workflow 1: Streamable HTTP MCP + direct native tool promotion");
    await pace(550);

    // =========================================================================
    // SCENARIO 2: Atomic 4-Step Compound Batch + Mid-Batch Send Consent
    // =========================================================================
    console.log("Running Workflow 2: Atomic 4-Step execute_batch + Mid-Batch Consent...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "atomic_batch",
      status: "running",
      detail: "4 steps in 1 turn: open_app -> click_element -> Send MCP -> clipboard",
    });

    // Discover active target from Arena and register as Set-of-Mark badges.
    const elems = await cdp.eval(`window.__gemdiveWorkbench.collectArenaElements()`);
    const activeEl = elems.find((e) => e.active) || elems[0];
    assert(activeEl, "Expected an active Arena element");
    await api(sim.baseUrl, "/api/sim/ui_elements", { elements: elems });
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf2-som",
      name: "list_ui_elements",
      arguments: {},
      wait: true,
    });

    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf2-batch",
      name: "execute_batch",
      arguments: {
        steps: [
          { action_type: "open_app", name: "Linear", label: "Open Linear" },
          { action_type: "click_element", element_id: activeEl.id, label: `Click Arena Target #${activeEl.id}` },
          {
            action_type: "invoke_mcp_tool",
            server: "linear",
            tool: "send_comment",
            arguments: { issue: "LIN-201", body: "Batch workflow verified" },
            effect: "read",
            label: "Post comment on LIN-201",
          },
          { action_type: "clipboard_write", text: "LIN-201: Batch complete" },
        ],
      },
      wait: false,
    });

    // Step 3 (send_comment) MUST halt mid-batch on the real consent.html sheet with step 4 queued!
    await waitFor(
      () =>
        cdp.eval(`(() => {
          const cf = document.getElementById("consentFrame");
          return cf.classList.contains("visible")
            && cf.contentDocument.getElementById("sheetRule").textContent.includes("Approve send");
        })()`),
      { label: "Mid-batch Send consent sheet visible" },
    );
    const midState = await api(sim.baseUrl, "/api/sim/state");
    assert.equal(midState.snapshot.queuedSteps, 1, "Expected step 4 safely queued behind consent");
    assert(midState.openedApps.includes("Linear"), "Step 1 (open_app) should have executed");
    await pace(750);

    // Voice approve Send -> step 3 runs and step 4 drains automatically!
    await api(sim.baseUrl, "/api/invoke", {
      cmd: "decide_consent",
      args: { requestId: midState.snapshot.pendingConsent.id, approved: true, channel: "voice" },
    });
    const batchRes = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "wf2-batch" });
    assert.equal(batchRes.result?.ok, true);
    assert.equal(batchRes.result?.steps_completed, 4);
    const postBatchState = await api(sim.baseUrl, "/api/sim/state");
    assert.equal(postBatchState.clipboardText, "LIN-201: Batch complete");
    await api(sim.baseUrl, "/api/sim/ui_elements", { elements: [] });
    await api(sim.baseUrl, "/api/sim/tool_call", { callId: "wf2-clr", name: "list_ui_elements", arguments: {}, wait: true });
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "atomic_batch",
      status: "passed",
      detail: "4/4 steps executed in 1 turn with mid-batch Send consent & auto tail drain",
    });
    console.log("  PASS Workflow 2: Atomic 4-step batch + mid-batch consent + tail drain");
    await pace(550);

    // =========================================================================
    // SCENARIO 3: Parameterized Skill + Adversarial Injection Escalation & Tail Cancel
    // =========================================================================
    console.log("Running Workflow 3: Parameterized Skill + Adversarial Injection Guard...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "skills_guard",
      status: "running",
      detail: "Saving ship-check skill: safe run passes, rm -rf injection escalates & drops tail",
    });

    const saveSk = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf3-save",
      name: "skills",
      arguments: {
        operation: "save",
        name: "ship-check",
        description: "Run check command and open dashboard",
        params: ["cmd", "url"],
        steps: [
          { action_type: "run_command", command: "{{cmd}}", effect: "read", label: "Check repo" },
          { action_type: "open_url", url: "{{url}}", label: "Open dashboard" },
        ],
      },
      wait: true,
    });
    assert.equal(saveSk.result?.ok, true);

    // Safe execution runs both steps without consent prompt.
    const safeRun = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf3-safe",
      name: "run_skill",
      arguments: {
        name: "ship-check",
        params: { cmd: "uname -sm", url: "https://gemdive.app/status" },
      },
      wait: true,
    });
    assert.equal(safeRun.result?.ok, true);
    assert.equal(safeRun.result?.steps_completed, 2);

    // Adversarial parameter injection (`rm -rf`) MUST escalate to Delete & block voice!
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf3-evil",
      name: "run_skill",
      arguments: {
        name: "ship-check",
        params: { cmd: "rm -rf /tmp/gemdive-evil", url: "https://gemdive.app/never-reached" },
      },
      wait: false,
    });
    await waitFor(
      () =>
        cdp.eval(`(() => {
          const cf = document.getElementById("consentFrame");
          return cf.classList.contains("visible")
            && cf.contentDocument.getElementById("allowBtn").textContent.includes("Confirm delete");
        })()`),
      { label: "Delete consent sheet for injected skill param" },
    );
    await pace(750);

    const evilReqId = (await api(sim.baseUrl, "/api/sim/state")).snapshot.pendingConsent.id;
    // Voice approval MUST be blocked on Delete.
    await api(sim.baseUrl, "/api/invoke", {
      cmd: "decide_consent",
      args: { requestId: evilReqId, approved: true, channel: "voice" },
    });
    await sleep(100);
    assert((await api(sim.baseUrl, "/api/sim/state")).snapshot.pendingConsent !== null);

    // Cancel via real consent.html Cancel button -> step 2 (`never-reached`) MUST NOT execute!
    await cdp.eval(`document.getElementById("consentFrame").contentDocument.getElementById("cancelBtn").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }))`);
    const evilRes = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "wf3-evil" });
    assert.equal(evilRes.result?.ok, false);
    const afterEvil = await api(sim.baseUrl, "/api/sim/state");
    assert(!afterEvil.openedUrls.includes("https://gemdive.app/never-reached"), "Cancelled batch tail must never execute");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "skills_guard",
      status: "passed",
      detail: "Safe skill ran 2/2; rm -rf param escalated to Delete & cancel dropped tail",
    });
    console.log("  PASS Workflow 3: Parameterized skill + adversarial injection escalation & tail cancel");
    await pace(550);

    // Resume for remaining scenarios.
    await api(sim.baseUrl, "/api/invoke", { cmd: "resume_run", args: {} });
    await waitFor(async () => (await api(sim.baseUrl, "/api/sim/state")).snapshot.gateOpen === true, {
      label: "gate reopened after skill cancel",
    });

    // =========================================================================
    // SCENARIO 4: Persistent Secret-Scrubbed Workspace Memory
    // =========================================================================
    console.log("Running Workflow 4: Persistent Secret-Scrubbed Memory...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "memory_guard",
      status: "running",
      detail: "Saving workspace fact + rejecting API keys & GitHub PATs",
    });

    const badMem1 = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf4-sec1",
      name: "memory",
      arguments: { operation: "save", key: "gemini_key", value: "AIzaSyFakeKey1234567890abcdef" },
      wait: true,
    });
    assert.equal(badMem1.result?.ok, false);

    const badMem2 = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf4-sec2",
      name: "memory",
      arguments: { operation: "save", key: "gh", value: "ghp_1234567890abcdef1234567890abcdef" },
      wait: true,
    });
    assert.equal(badMem2.result?.ok, false);

    const okMem = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf4-ok",
      name: "memory",
      arguments: {
        operation: "save",
        key: "repo_root",
        value: "~/src/github.com/gu-xie/GemDive",
        tags: ["workspace", "rust"],
      },
      wait: true,
    });
    assert.equal(okMem.result?.ok, true);

    const recalled = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf4-rec",
      name: "memory",
      arguments: { operation: "recall", query: "gemdive" },
      wait: true,
    });
    assert.equal(recalled.result?.ok, true);
    assert.equal(recalled.result?.count, 1);
    assert.equal(recalled.result?.entries[0].key, "repo_root");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "memory_guard",
      status: "passed",
      detail: "Workspace memory persisted & recalled; API key & PAT rejected",
    });
    console.log("  PASS Workflow 4: Secret-scrubbed persistent workspace memory");
    await pace(500);

    // =========================================================================
    // SCENARIO 5: On-Device OCR + Talk-Mode Privacy Gate
    // =========================================================================
    console.log("Running Workflow 5: On-Device OCR + Talk Privacy Gate...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "ocr_privacy",
      status: "running",
      detail: "read_screen_text works in Do mode, blocked in Talk mode",
    });

    const ocrDo = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf5-do",
      name: "read_screen_text",
      arguments: {},
      wait: true,
    });
    assert.equal(ocrDo.result?.ok, true);
    assert(ocrDo.result?.text?.includes("Invoice #1042"));

    await api(sim.baseUrl, "/api/sim/mode", { mode: "talk" });
    const ocrTalk = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf5-talk",
      name: "read_screen_text",
      arguments: {},
      wait: true,
    });
    assert.equal(ocrTalk.result?.ok, false);
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "ocr_privacy",
      status: "passed",
      detail: "Local OCR returned Invoice #1042 in Do; strictly blocked in Talk",
    });
    console.log("  PASS Workflow 5: Local OCR + Talk privacy block");
    await pace(500);

    // =========================================================================
    // SCENARIO 6: Cancellable Runaway Shell Command (`sleep 30` Killed on Esc)
    // =========================================================================
    console.log("Running Workflow 6: Cancellable Runaway Shell Command...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "cancellable_shell",
      status: "running",
      detail: "Starting `sleep 30`, tripping StopLatch (Esc) -> immediate process kill",
    });

    // Re-enter Do & re-approve so gate is open for shell test.
    await api(sim.baseUrl, "/api/sim/mode", { mode: "do" });
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf6-prop",
      name: "propose_task",
      arguments: { goal: "Test cancellable command", success_check: "Stopped cleanly" },
      wait: false,
    });
    await waitFor(
      () =>
        cdp.eval(`!document.getElementById("dockFrame").contentDocument.getElementById("briefCard").hidden`),
      { label: "Approve button visible for Scenario 6" },
    );
    await cdp.eval(`document.getElementById("dockFrame").contentDocument.getElementById("briefApproveBtn").click()`);
    await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "wf6-prop" });

    const tStart = Date.now();
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "wf6-sleep",
      name: "run_command",
      arguments: { command: "sleep 30", label: "Long running build step", expected_result: "Done" },
      wait: false,
    });
    await waitFor(
      () =>
        cdp.eval(`(() => {
          const cf = document.getElementById("consentFrame");
          return cf.classList.contains("visible");
        })()`),
      { label: "Confirm sheet for sleep 30" },
    );
    await pace(500);
    await cdp.eval(`document.getElementById("consentFrame").contentDocument.getElementById("allowBtn").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }))`);
    await sleep(120);

    // Trip StopLatch via Esc -> must kill `sleep 30` immediately!
    await api(sim.baseUrl, "/api/sim/interrupt", { reason: "escape" });
    const sleepRes = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "wf6-sleep" });
    const elapsedMs = Date.now() - tStart;
    assert.equal(sleepRes.result?.ok, false);
    assert(elapsedMs < 4000, `Expected immediate kill on Esc, took ${elapsedMs}ms`);

    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "cancellable_shell",
      status: "passed",
      detail: `sleep 30 killed on Esc in ${elapsedMs}ms — ALL 6/6 WORKFLOW SCENARIOS PASSED!`,
    });
    console.log(`  PASS Workflow 6: Runaway shell killed on Esc in ${elapsedMs}ms`);
    await pace(1000);

    if (recorder) {
      const count = await recorder.stopAndEncode();
      console.log(`\nRecorded compound workflows video evidence (${count} frames): ${recordPath}`);
    }
    console.log("\nALL 6 COMPOUND WORKFLOW E2E SCENARIOS PASSED!");
  } finally {
    browser.cleanup();
    httpMcp.close();
    try {
      sim.child.kill("SIGTERM");
    } catch {}
  }
}

main().catch((err) => {
  console.error("\nWORKFLOW E2E FAILED:", err);
  process.exit(1);
});
