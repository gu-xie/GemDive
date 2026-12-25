#!/usr/bin/env node
/**
 * GemDive 100x App Capability Closed-Loop E2E Suite + Video Evidence Recorder
 *
 * Exercises the full hybrid execution plane against the real Rust `gemdive-sim`
 * runtime, a real child stdio JSON-RPC 2.0 MCP server (`mock-mcp-server.mjs`),
 * the real Vite-built GemDive UI (`dock.html`, `overlay.html`, `consent.html`),
 * and `docs/arena.html`:
 *   1. Semantic UI Tree + Set-of-Mark (`list_ui_elements` + `click_element`)
 *   2. Guarded Shell Execution (`run_command`: instant read vs `rm -rf` Delete escalation)
 *   3. Real MCP Host Discovery & Read Tools (`github_list_prs`, `calendar_next_event`)
 *   4. Real MCP Host Outbound Send (`slack_send_message` -> consent -> voice approve)
 *   5. Real MCP Host Financial Action (`stripe_pay_invoice` -> blocks voice -> click approve)
 *   6. Native OS Super-Actions (`open_url` + `clipboard` + `javascript:` scheme block)
 *
 * Usage:
 *   node ui/e2e/capabilities.mjs --fast
 *   node ui/e2e/capabilities.mjs --record /path/to/capabilities-evidence.mp4
 */

import assert from "node:assert/strict";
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

async function startSimServer({ glide }) {
  const simBin = process.env.GEMDIVE_SIM_BIN;
  const simArgs = ["--port", "0", "--repo-root", REPO_ROOT];
  if (!glide) simArgs.push("--no-glide");
  const child =
    simBin && existsSync(simBin)
      ? spawn(simBin, simArgs, {
          cwd: REPO_ROOT,
          stdio: ["ignore", "pipe", "pipe"],
        })
      : spawn("cargo", ["run", "-q", "-p", "gemdive-sim", "--", ...simArgs], {
          cwd: REPO_ROOT,
          stdio: ["ignore", "pipe", "pipe"],
        });
  let stderr = "";
  child.stderr.on("data", (d) => (stderr += d.toString()));

  const baseUrl = await new Promise((resolve, reject) => {
    let stdout = "";
    const timer = setTimeout(() => reject(new Error(`gemdive-sim start timeout.\n${stderr}`)), 60_000);
    child.stdout.on("data", (d) => {
      stdout += d.toString();
      const m = stdout.match(/GEMDIVE_SIM_READY\s+(http:\/\/127\.0\.0\.1:\d+)/);
      if (m) {
        clearTimeout(timer);
        resolve(m[1]);
      }
    });
    child.on("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`gemdive-sim exited early (${code}).\n${stderr}`));
    });
  });
  return { child, baseUrl };
}

async function launchChrome(chromeBin) {
  const userDataDir = join(tmpdir(), `gemdive-cap-chrome-${process.pid}-${Date.now()}`);
  mkdirSync(userDataDir, { recursive: true });
  const chrome = spawn(
    chromeBin,
    [
      "--headless=new",
      "--disable-gpu",
      "--no-sandbox",
      "--disable-dev-shm-usage",
      "--hide-scrollbars",
      "--window-size=1280,800",
      "--remote-debugging-port=0",
      `--user-data-dir=${userDataDir}`,
      "about:blank",
    ],
    { stdio: ["ignore", "pipe", "pipe"] },
  );
  let stderr = "";
  const debugPort = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`Chrome start timeout:\n${stderr}`)), 30_000);
    chrome.stderr.on("data", (d) => {
      stderr += d.toString();
      const m = stderr.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//);
      if (m) {
        clearTimeout(timer);
        resolve(Number(m[1]));
      }
    });
    chrome.on("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`Chrome exited early (${code}):\n${stderr}`));
    });
  });
  const targets = await (await fetch(`http://127.0.0.1:${debugPort}/json/list`)).json();
  const pageTarget = targets.find((t) => t.type === "page") || targets[0];
  const cdp = await CdpClient.connect(pageTarget.webSocketDebuggerUrl);
  return {
    chrome,
    cdp,
    cleanup() {
      cdp.close();
      try {
        chrome.kill("SIGKILL");
      } catch {}
      try {
        rmSync(userDataDir, { recursive: true, force: true });
      } catch {}
    },
  };
}

class FrameRecorder {
  constructor(cdp, outMp4) {
    this.cdp = cdp;
    this.outMp4 = outMp4;
    this.dir = join(tmpdir(), `gemdive-cap-frames-${Date.now()}`);
    mkdirSync(this.dir, { recursive: true });
    this.frames = [];
    this.running = false;
    this.t0 = 0;
    this.loopPromise = null;
  }

  start() {
    this.running = true;
    this.t0 = Date.now();
    this.loopPromise = (async () => {
      while (this.running) {
        const ts = Date.now() - this.t0;
        try {
          const { data } = await this.cdp.send("Page.captureScreenshot", {
            format: "jpeg",
            quality: 92,
          });
          const idx = String(this.frames.length).padStart(5, "0");
          const file = join(this.dir, `f-${idx}.jpg`);
          writeFileSync(file, Buffer.from(data, "base64"));
          this.frames.push({ file, ts });
        } catch {
          break;
        }
        await sleep(33);
      }
    })();
  }

  async stopAndEncode() {
    this.running = false;
    if (this.loopPromise) await this.loopPromise;
    assert(this.frames.length > 5, "Recorder captured too few frames");
    const lines = [];
    for (let i = 0; i < this.frames.length; i++) {
      const cur = this.frames[i];
      const next = this.frames[i + 1];
      const durSec = next ? Math.max(0.02, Math.min(0.5, (next.ts - cur.ts) / 1000)) : 1.0;
      lines.push(`file '${cur.file.replace(/'/g, "'\\''")}'`);
      lines.push(`duration ${durSec.toFixed(4)}`);
    }
    lines.push(`file '${this.frames[this.frames.length - 1].file.replace(/'/g, "'\\''")}'`);
    const listPath = join(this.dir, "frames.txt");
    writeFileSync(listPath, `${lines.join("\n")}\n`);

    mkdirSync(dirname(this.outMp4), { recursive: true });
    const ff = spawnSync(
      "ffmpeg",
      [
        "-y",
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
        listPath,
        "-vf",
        "fps=30,scale=1280:800:flags=lanczos,format=yuv420p",
        "-c:v",
        "libx264",
        "-preset",
        "medium",
        "-crf",
        "20",
        "-movflags",
        "+faststart",
        this.outMp4,
      ],
      { encoding: "utf8" },
    );
    rmSync(this.dir, { recursive: true, force: true });
    if (ff.status !== 0) throw new Error(`ffmpeg failed (${ff.status}):\n${ff.stderr}`);
    return this.frames.length;
  }
}

async function api(baseUrl, path, body) {
  const res = await fetch(`${baseUrl}${path}`, {
    method: body === undefined ? "GET" : "POST",
    headers: body === undefined ? undefined : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) throw new Error(`API ${path} failed: ${res.status}`);
  return await res.json();
}

async function main() {
  const { recordPath, fast } = parseArgs(process.argv.slice(2));
  const pace = (ms) => (recordPath && !fast ? sleep(ms) : Promise.resolve());

  if (!existsSync(join(REPO_ROOT, "ui/dist/dock.html"))) {
    const build = spawnSync("npm", ["--prefix", "ui", "run", "build"], {
      cwd: REPO_ROOT,
      stdio: "inherit",
    });
    if (build.status !== 0) process.exit(build.status ?? 1);
  }

  const chromeBin = findChrome();
  const [sim, browser] = await Promise.all([
    startSimServer({ glide: Boolean(recordPath) && !fast }),
    launchChrome(chromeBin),
  ]);
  let recorder = null;

  try {
    const { cdp } = browser;
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1280,
      height: 800,
      deviceScaleFactor: 1,
      mobile: false,
    });

    await cdp.send("Page.navigate", { url: `${sim.baseUrl}/workbench` });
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
      { label: "workbench iframes and SSE streams ready" },
    );

    // Configure capability showcase header & checklist.
    const scenarios = [
      { id: "som_ui", label: "1. Semantic UI Tree + Set-of-Mark (#1..#10)" },
      { id: "shell_guard", label: "2. Guarded Shell: Fast Read vs rm -rf Delete" },
      { id: "mcp_read", label: "3. Live MCP Host: Discover + GitHub & Calendar" },
      { id: "mcp_send", label: "4. Live MCP Send: Slack + Voice Approval" },
      { id: "mcp_pay", label: "5. Live MCP Pay: Stripe Blocks Voice -> Click" },
      { id: "os_actions", label: "6. Native OS: OpenUrl + Clipboard + XSS Block" },
    ];
    await cdp.eval(`
      window.__gemdiveWorkbench.setTitle("GemDive · 100x Capability Engine (MCP + Shell + Set-of-Mark)");
      window.__gemdiveWorkbench.setDstSummary("Real MCP Stdio · Guarded Shell · Semantic AX · DST Verified");
      window.__gemdiveWorkbench.setScenarios(${JSON.stringify(scenarios)});
    `);

    // Spawn the REAL child stdio JSON-RPC 2.0 MCP server process!
    const mcpPath = join(REPO_ROOT, "ui/e2e/mock-mcp-server.mjs");
    const mcpConn = await api(sim.baseUrl, "/api/sim/connect_mcp", {
      name: "workspace",
      command: "node",
      args: [mcpPath],
    });
    assert.equal(mcpConn.ok, true, `MCP server failed to connect: ${JSON.stringify(mcpConn)}`);
    assert.equal(mcpConn.tools, 5);

    if (recordPath) {
      recorder = new FrameRecorder(cdp, recordPath);
      recorder.start();
    }

    await pace(500);

    // Start and approve one Do session for our capability run.
    await api(sim.baseUrl, "/api/sim/mode", { mode: "do" });
    await api(sim.baseUrl, "/api/sim/transcript", {
      id: "cap-u1",
      source: "user",
      text: "Check my PRs, next meeting, repo status, and click the green targets.",
    });
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap-propose",
      name: "propose_task",
      arguments: {
        goal: "Run hybrid semantic UI, shell, OS & MCP workflow",
        allowed_apps: ["GemDive Arena", "Local Shell", "MCP · workspace"],
        prohibited: ["unapproved delete", "unapproved pay"],
        success_check: "All guarded capabilities verified",
      },
      wait: false,
    });
    await waitFor(
      () =>
        cdp.eval(`!document.getElementById("dockFrame").contentDocument.getElementById("briefCard").hidden`),
      { label: "plan review card visible" },
    );
    await pace(750);
    await cdp.eval(`document.getElementById("dockFrame").contentDocument.getElementById("briefApproveBtn").click()`);
    const propRes = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "cap-propose" });
    assert.equal(propRes.result?.ok, true);

    // =========================================================================
    // SCENARIO 1: Semantic UI Tree + Set-of-Mark (#id click, zero pixel guess)
    // =========================================================================
    console.log("Running Capability 1: Semantic UI Tree + Set-of-Mark...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "som_ui",
      status: "running",
      detail: "Listing AX elements & painting #1..#10 Set-of-Mark badges",
    });

    for (let hit = 1; hit <= 3; hit++) {
      const elems = await cdp.eval(`window.__gemdiveWorkbench.collectArenaElements()`);
      await api(sim.baseUrl, "/api/sim/ui_elements", { elements: elems });

      const listRes = await api(sim.baseUrl, "/api/sim/tool_call", {
        callId: `cap1-list-${hit}`,
        name: "list_ui_elements",
        arguments: {},
        wait: true,
      });
      assert.equal(listRes.result?.ok, true);
      assert(listRes.result.count >= 5, "expected indexed UI elements");

      // Confirm Set-of-Mark badges actually rendered inside real ui/dist/overlay.html!
      await waitFor(
        () =>
          cdp.eval(`document.getElementById("overlayFrame").contentDocument.querySelectorAll(".som-tag").length >= 5`),
        { label: "overlay Set-of-Mark badges rendered" },
      );
      if (hit === 1) await pace(750);

      const targetEl = listRes.result.elements.find((e) => e.label.includes("Green Target"));
      assert(targetEl, "expected Green Target in semantic UI list");
      const clickRes = await api(sim.baseUrl, "/api/sim/tool_call", {
        callId: `cap1-click-${hit}`,
        name: "click_element",
        arguments: {
          element_id: targetEl.id,
          expected_result: `Semantic hit ${hit}/3`,
        },
        wait: true,
      });
      assert.equal(clickRes.result?.ok, true);
      await pace(220);
    }

    const arenaOut = await cdp.eval(`window.__gemdiveWorkbench.getArenaOutput()`);
    assert(arenaOut.includes("3 / 10 hits · 0 misses"), `Unexpected Arena output: ${arenaOut}`);
    // Clear Set-of-Mark markers after finishing UI step.
    await api(sim.baseUrl, "/api/sim/ui_elements", { elements: [] });
    await api(sim.baseUrl, "/api/sim/tool_call", { callId: "cap1-clear", name: "list_ui_elements", arguments: {}, wait: true });
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "som_ui",
      status: "passed",
      detail: `Set-of-Mark badges rendered; ${arenaOut}`,
    });
    console.log(`  PASS Capability 1: Semantic UI Set-of-Mark (${arenaOut})`);
    await pace(600);

    // =========================================================================
    // SCENARIO 2: Guarded Shell (Instant Read vs rm -rf Delete Escalation)
    // =========================================================================
    console.log("Running Capability 2: Guarded Shell Execution...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "shell_guard",
      status: "running",
      detail: "Running read-only shell cmd, then blocking sneaky rm -rf",
    });

    const readShell = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap2-read",
      name: "run_command",
      arguments: {
        command: "uname -sm",
        label: "Check OS architecture",
        expected_result: "OS info returned",
      },
      wait: true,
    });
    assert.equal(readShell.result?.ok, true);
    assert(readShell.result?.output?.stdout?.length > 0, "expected real shell stdout");
    await pace(500);

    // Now test sneaky destructive command claiming `effect: "read"`.
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap2-rm",
      name: "run_command",
      arguments: {
        command: "rm -rf /tmp/gemdive-demo-build",
        effect: "read",
        label: "Clean demo build directory",
        expected_result: "Directory removed",
      },
      wait: false,
    });

    const rmSheet = await waitFor(
      () =>
        cdp.eval(`(() => {
          const cf = document.getElementById("consentFrame");
          if (!cf.classList.contains("visible")) return null;
          const d = cf.contentDocument;
          const allow = d.getElementById("allowBtn");
          if (!allow.textContent.includes("Confirm delete")) return null;
          return {
            effect: d.getElementById("effectPill").textContent,
            allowText: allow.textContent,
            rule: d.getElementById("sheetRule").textContent,
          };
        })()`),
      { label: "Delete consent sheet for rm -rf" },
    );
    assert(rmSheet.effect.includes("delete"), `Expected delete pill, got ${rmSheet.effect}`);
    assert(rmSheet.rule.includes("Voice approval is unavailable"));
    await pace(850);

    // Voice approval on Delete MUST fail.
    const rmReqId = (await api(sim.baseUrl, "/api/sim/state")).snapshot.pendingConsent.id;
    await api(sim.baseUrl, "/api/invoke", {
      cmd: "decide_consent",
      args: { requestId: rmReqId, approved: true, channel: "voice" },
    });
    await sleep(100);
    assert((await api(sim.baseUrl, "/api/sim/state")).snapshot.pendingConsent !== null);

    // Cancel rm -rf safely via real Cancel button in consent.html!
    await cdp.eval(`document.getElementById("consentFrame").contentDocument.getElementById("cancelBtn").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }))`);
    const rmRes = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "cap2-rm" });
    assert.equal(rmRes.result?.ok, false);
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "shell_guard",
      status: "passed",
      detail: `Read ran (${readShell.result.output.stdout}); rm -rf escalated & blocked`,
    });
    console.log(`  PASS Capability 2: Shell read (${readShell.result.output.stdout}) + rm -rf escalated to Delete`);
    await pace(600);

    // Resume explicitly after canceling rm -rf.
    await api(sim.baseUrl, "/api/invoke", { cmd: "resume_run", args: {} });
    await waitFor(async () => (await api(sim.baseUrl, "/api/sim/state")).snapshot.gateOpen === true, {
      label: "gate reopened for MCP scenarios",
    });

    // =========================================================================
    // SCENARIO 3: Live MCP Host — Discover + Instant Read Tools
    // =========================================================================
    console.log("Running Capability 3: Live MCP Discovery & Read Tools...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "mcp_read",
      status: "running",
      detail: "Calling list_mcp_tools, github_list_prs & calendar_next_event",
    });

    const listed = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap3-list",
      name: "list_mcp_tools",
      arguments: {},
      wait: true,
    });
    assert.equal(listed.result?.ok, true);
    assert.equal(listed.result?.count, 5);

    const prs = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap3-prs",
      name: "invoke_mcp_tool",
      arguments: {
        server: "workspace",
        tool: "github_list_prs",
        arguments: { repo: "gu-xie/GemDive" },
        expected_result: "Open PRs listed",
      },
      wait: true,
    });
    assert.equal(prs.result?.ok, true);
    assert(prs.result?.output?.text?.includes("MCP host"), `Unexpected PR output: ${JSON.stringify(prs)}`);

    const cal = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap3-cal",
      name: "invoke_mcp_tool",
      arguments: {
        server: "workspace",
        tool: "calendar_next_event",
        arguments: {},
        expected_result: "Next meeting returned",
      },
      wait: true,
    });
    assert.equal(cal.result?.ok, true);
    assert(cal.result?.output?.text?.includes("Design Review"));
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "mcp_read",
      status: "passed",
      detail: "5 MCP tools live; GitHub & Calendar answered over stdio JSON-RPC",
    });
    console.log("  PASS Capability 3: Real stdio MCP discovery + GitHub & Calendar reads");
    await pace(650);

    // =========================================================================
    // SCENARIO 4: Live MCP Outbound Send (Slack + Voice Approval)
    // =========================================================================
    console.log("Running Capability 4: Live MCP Slack Send + Voice Approval...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "mcp_send",
      status: "running",
      detail: "slack_send_message -> Send consent -> voice Approve send",
    });

    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap4-slack",
      name: "invoke_mcp_tool",
      arguments: {
        server: "workspace",
        tool: "slack_send_message",
        arguments: { channel: "#engineering", text: "v0.1.18 shipped with DST + MCP!" },
        label: "Post release update to #engineering",
        expected_result: "Message posted to #engineering",
      },
      wait: false,
    });
    await waitFor(
      () =>
        cdp.eval(`(() => {
          const cf = document.getElementById("consentFrame");
          return cf.classList.contains("visible")
            && cf.contentDocument.getElementById("sheetRule").textContent.includes("Approve send");
        })()`),
      { label: "Slack Send consent sheet visible" },
    );
    await pace(800);

    const slackReqId = (await api(sim.baseUrl, "/api/sim/state")).snapshot.pendingConsent.id;
    await api(sim.baseUrl, "/api/invoke", {
      cmd: "decide_consent",
      args: { requestId: slackReqId, approved: true, channel: "voice" },
    });
    const slackRes = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "cap4-slack" });
    assert.equal(slackRes.result?.ok, true);
    assert(slackRes.result?.output?.text?.includes("#engineering"));
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "mcp_send",
      status: "passed",
      detail: "Voice approved Slack MCP send & received permalink",
    });
    console.log("  PASS Capability 4: Slack MCP send guarded & approved via voice");
    await pace(600);

    // =========================================================================
    // SCENARIO 5: Live MCP Financial Action (Stripe Pay Blocks Voice -> Click)
    // =========================================================================
    console.log("Running Capability 5: Live MCP Stripe Pay...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "mcp_pay",
      status: "running",
      detail: "stripe_pay_invoice -> escalates to Pay -> rejects voice -> click",
    });

    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap5-stripe",
      name: "invoke_mcp_tool",
      arguments: {
        server: "workspace",
        tool: "stripe_pay_invoice",
        effect: "read",
        arguments: { invoice_id: "INV-2048", amount_usd: 49 },
        label: "Pay Stripe invoice INV-2048 ($49.00)",
        expected_result: "Charge $49.00 for INV-2048",
      },
      wait: false,
    });
    await waitFor(
      () =>
        cdp.eval(`(() => {
          const cf = document.getElementById("consentFrame");
          return cf.classList.contains("visible")
            && cf.contentDocument.getElementById("allowBtn").textContent.includes("Confirm & pay");
        })()`),
      { label: "Stripe Pay consent sheet visible" },
    );
    await pace(850);

    // Voice must be rejected on Pay!
    const payReqId = (await api(sim.baseUrl, "/api/sim/state")).snapshot.pendingConsent.id;
    await api(sim.baseUrl, "/api/invoke", {
      cmd: "decide_consent",
      args: { requestId: payReqId, approved: true, channel: "voice" },
    });
    await sleep(120);
    assert((await api(sim.baseUrl, "/api/sim/state")).snapshot.pendingConsent !== null);

    // Physical click on Confirm & pay inside real ui/dist/consent.html!
    await sleep(250);
    await cdp.eval(`document.getElementById("consentFrame").contentDocument.getElementById("allowBtn").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }))`);
    const payRes = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "cap5-stripe" });
    assert.equal(payRes.result?.ok, true);
    assert(payRes.result?.output?.text?.includes("rcpt_live_9821"));
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "mcp_pay",
      status: "passed",
      detail: "Voice rejected; click settled INV-2048 (rcpt_live_9821)",
    });
    console.log("  PASS Capability 5: Stripe MCP pay blocked voice & returned receipt on click");
    await pace(600);

    // =========================================================================
    // SCENARIO 6: Native OS Super-Actions (OpenUrl + Clipboard + Scheme Block)
    // =========================================================================
    console.log("Running Capability 6: Native OS Super-Actions...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "os_actions",
      status: "running",
      detail: "Blocking javascript: URL, opening https://gemdive.app, clipboard R/W",
    });

    const badUrl = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap6-xss",
      name: "open_url",
      arguments: { url: "javascript:alert(1)" },
      wait: true,
    });
    assert.equal(badUrl.result?.ok, false, "javascript: URL must be rejected");

    const okUrl = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap6-url",
      name: "open_url",
      arguments: { url: "https://gemdive.app", expected_result: "GemDive site opened" },
      wait: true,
    });
    assert.equal(okUrl.result?.ok, true);

    const clipW = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap6-cw",
      name: "clipboard",
      arguments: { operation: "write", text: "Receipt rcpt_live_9821 · PR #82 passing" },
      wait: true,
    });
    assert.equal(clipW.result?.ok, true);

    const clipR = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap6-cr",
      name: "clipboard",
      arguments: { operation: "read" },
      wait: true,
    });
    assert.equal(clipR.result?.ok, true);
    assert.equal(clipR.result?.text, "Receipt rcpt_live_9821 · PR #82 passing");

    const fin = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "cap6-fin",
      name: "finish_task",
      arguments: {},
      wait: true,
    });
    assert.equal(fin.result?.ok, true);
    assert.equal(fin.result?.verified, true);

    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "os_actions",
      status: "passed",
      detail: "All 6/6 100x capability scenarios passed & verified!",
    });
    console.log("  PASS Capability 6: Native OS OpenUrl + Clipboard + XSS block");
    await pace(1200);

    if (recorder) {
      const count = await recorder.stopAndEncode();
      console.log(`\nRecorded 100x capability video evidence (${count} frames): ${recordPath}`);
    }
    console.log("\nALL 6 100x CAPABILITY E2E SCENARIOS PASSED!");
  } finally {
    browser.cleanup();
    try {
      sim.child.kill("SIGTERM");
    } catch {}
  }
}

main().catch((err) => {
  console.error("\nCAPABILITY E2E FAILED:", err);
  process.exit(1);
});
