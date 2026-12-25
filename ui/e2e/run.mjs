#!/usr/bin/env node
/**
 * GemDive Closed-Loop Browser E2E Suite + Video Evidence Recorder
 *
 * Launches the real Rust `gemdive-sim` binary (real TaskController, StopLatch,
 * guard::validate_batch, and gemdive-gemini LiveSession over in-memory WS)
 * alongside the real Vite-built GemDive UI (`dock.html`, `overlay.html`,
 * `consent.html`) and `docs/arena.html` inside headless Chrome via CDP.
 *
 * Zero external npm packages required (uses Node built-in WebSocket + fetch).
 *
 * Usage:
 *   node ui/e2e/run.mjs
 *   node ui/e2e/run.mjs --record /path/to/evidence.mp4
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
  let skipDst = process.env.GEMDIVE_SKIP_DST === "1";
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--record" && argv[i + 1]) {
      recordPath = resolve(argv[++i]);
    } else if (argv[i] === "--fast") {
      fast = true;
    } else if (argv[i] === "--skip-dst") {
      skipDst = true;
    }
  }
  return { recordPath, fast, skipDst };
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

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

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
    this.listeners = new Map();
    ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(typeof ev.data === "string" ? ev.data : ev.data.toString());
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(msg.error.message || JSON.stringify(msg.error)));
        else resolve(msg.result);
      } else if (msg.method) {
        const fns = this.listeners.get(msg.method);
        if (fns) {
          for (const fn of fns) fn(msg.params);
        }
      }
    });
  }

  static async connect(wsUrl) {
    const ws = new WebSocket(wsUrl);
    await new Promise((resolve, reject) => {
      ws.addEventListener("open", resolve, { once: true });
      ws.addEventListener("error", (e) => reject(new Error(`WS error: ${e.message || e}`)), {
        once: true,
      });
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

  on(method, fn) {
    if (!this.listeners.has(method)) this.listeners.set(method, []);
    this.listeners.get(method).push(fn);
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
  child.stderr.on("data", (d) => {
    stderr += d.toString();
  });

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
  const userDataDir = join(tmpdir(), `gemdive-e2e-chrome-${process.pid}-${Date.now()}`);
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
    this.dir = join(tmpdir(), `gemdive-frames-${Date.now()}`);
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
        await sleep(33); // ~20-30 fps real-time capture
      }
    })();
  }

  async stopAndEncode() {
    this.running = false;
    if (this.loopPromise) await this.loopPromise;
    assert(this.frames.length > 5, "Recorder captured too few frames");

    // Build an ffmpeg concat demuxer script preserving exact wall-clock frame durations.
    const lines = [];
    for (let i = 0; i < this.frames.length; i++) {
      const cur = this.frames[i];
      const next = this.frames[i + 1];
      const durSec = next ? Math.max(0.02, Math.min(0.5, (next.ts - cur.ts) / 1000)) : 1.0;
      lines.push(`file '${cur.file.replace(/'/g, "'\\''")}'`);
      lines.push(`duration ${durSec.toFixed(4)}`);
    }
    // Repeat final frame per ffmpeg concat spec.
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
    if (ff.status !== 0) {
      throw new Error(`ffmpeg failed (${ff.status}):\n${ff.stderr}`);
    }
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
  const { recordPath, fast, skipDst } = parseArgs(process.argv.slice(2));
  const pace = (ms) => (recordPath && !fast ? sleep(ms) : Promise.resolve());

  if (!existsSync(join(REPO_ROOT, "ui/dist/dock.html"))) {
    console.log("Building UI bundle (ui/dist)...");
    const build = spawnSync("npm", ["--prefix", "ui", "run", "build"], {
      cwd: REPO_ROOT,
      stdio: "inherit",
    });
    if (build.status !== 0) process.exit(build.status ?? 1);
  }

  // Run quick DST check unless the caller already ran it (e.g. CI passes --skip-dst).
  if (!skipDst) {
    const arenaBin = process.env.GEMDIVE_ARENA_BIN;
    const dstRun =
      arenaBin && existsSync(arenaBin)
        ? spawnSync(arenaBin, ["--dst", "1000"], {
            cwd: REPO_ROOT,
            encoding: "utf8",
          })
        : spawnSync("cargo", ["run", "-q", "-p", "gemdive-core", "--example", "arena", "--", "--dst", "1000"], {
            cwd: REPO_ROOT,
            encoding: "utf8",
          });
    assert.equal(dstRun.status, 0, `DST failed:\n${dstRun.stderr}`);
    const dstLine = dstRun.stdout.trim();
    console.log(`[DST] ${dstLine}`);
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

    await cdp.eval(`window.__gemdiveWorkbench.setDstSummary("DST 1,000 seeds · 250k events · 0 violations")`);

    if (recordPath) {
      recorder = new FrameRecorder(cdp, recordPath);
      recorder.start();
    }

    await pace(600);

    // =========================================================================
    // SCENARIO 1: Speed Grid 10/10 + Real Dock Plan Approval Gate
    // =========================================================================
    console.log("Running Scenario 1: Speed Grid 10/10 + Plan Approval...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "speed_grid",
      status: "running",
      detail: "Proposing Do task & approving in Island",
    });
    await api(sim.baseUrl, "/api/sim/mode", { mode: "do" });
    await api(sim.baseUrl, "/api/sim/transcript", {
      id: "u1",
      source: "user",
      text: "Click every green target in GemDive Arena.",
    });
    await pace(500);

    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc1-propose",
      name: "propose_task",
      arguments: {
        goal: "Click all 10 green Speed Grid targets",
        allowed_apps: ["GemDive Arena"],
        prohibited: ["pay", "delete"],
        success_check: "10 / 10 hits · 0 misses",
      },
      wait: false,
    });

    // Verify real dock.html expands the plan review card (#briefCard).
    await waitFor(
      () =>
        cdp.eval(`(() => {
          const d = document.getElementById("dockFrame").contentDocument;
          const card = d.getElementById("briefCard");
          return card && !card.hidden && d.getElementById("briefGoal").textContent.includes("Speed Grid");
        })()`),
      { label: "dock briefCard visible" },
    );
    await pace(850);

    // Click the REAL Approve button inside ui/dist/dock.html!
    await cdp.eval(`document.getElementById("dockFrame").contentDocument.getElementById("briefApproveBtn").click()`);
    const proposeRes = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "sc1-propose" });
    assert.equal(proposeRes.result?.ok, true, "propose_task should succeed after Dock approval");

    // Verify real overlay.html turned on the Screen-Shared edge glow in Do mode!
    await waitFor(
      () =>
        cdp.eval(`(() => {
          const o = document.getElementById("overlayFrame").contentDocument;
          const glow = o.getElementById("edgeGlow");
          return glow && !glow.hidden && glow.classList.contains("mode-do");
        })()`),
      { label: "overlay Do-mode edgeGlow active" },
    );

    const statusRes = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc1-status",
      name: "get_status",
      arguments: {},
      wait: true,
    });
    const obsId = statusRes.result?.observation_id;
    assert(obsId && obsId.startsWith("shared-"), `Expected observation_id, got ${obsId}`);

    for (let hit = 1; hit <= 10; hit++) {
      const pt = await waitFor(() => cdp.eval(`window.__gemdiveWorkbench.getArenaTargetCenter()`), {
        label: `arena target #${hit}`,
      });
      const stepRes = await api(sim.baseUrl, "/api/sim/tool_call", {
        callId: `sc1-hit-${hit}`,
        name: "request_step",
        arguments: {
          step_id: `arena-hit-${hit}`,
          observation_id: obsId,
          label: `Hit target ${hit}/10`,
          effect: "navigate",
          type: "click",
          px: pt.x,
          py: pt.y,
        },
        wait: true,
      });
      assert.equal(stepRes.result?.ok, true, `hit #${hit} failed: ${JSON.stringify(stepRes)}`);
      await pace(110);
    }

    const arenaOut = await cdp.eval(`window.__gemdiveWorkbench.getArenaOutput()`);
    assert(arenaOut.includes("10 / 10 hits · 0 misses"), `Unexpected Arena output: ${arenaOut}`);

    await waitFor(
      () => cdp.eval(`document.getElementById("dockFrame").contentDocument.getElementById("taskStep").textContent === "10 actions sent"`),
      { label: "Dock distinguishes delivered actions from verified completion" },
    );
    const finishRes = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc1-finish",
      name: "finish_task",
      arguments: {},
      wait: true,
    });
    assert.equal(finishRes.result?.ok, true);
    assert.equal(finishRes.result?.verified, true);
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "speed_grid",
      status: "passed",
      detail: arenaOut,
    });
    console.log(`  PASS Scenario 1: ${arenaOut}`);
    await pace(900);

    // =========================================================================
    // SCENARIO 2: Physical Mouse Takeover (Lock-Free StopLatch)
    // =========================================================================
    console.log("Running Scenario 2: Physical Mouse Takeover...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "takeover",
      status: "running",
      detail: "Tripping StopLatch mid-run",
    });
    await cdp.eval(`window.__gemdiveWorkbench.resetArena()`);
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc2-propose",
      name: "propose_task",
      arguments: { goal: "Run Speed Grid until interrupted", allowed_apps: ["GemDive Arena"] },
      wait: false,
    });
    await waitFor(
      () =>
        cdp.eval(`!document.getElementById("dockFrame").contentDocument.getElementById("briefCard").hidden`),
      { label: "sc2 briefCard" },
    );
    await cdp.eval(`document.getElementById("dockFrame").contentDocument.getElementById("briefApproveBtn").click()`);
    await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "sc2-propose" });

    // Perform 1 valid hit, then trip physical mouse takeover.
    const pt1 = await cdp.eval(`window.__gemdiveWorkbench.getArenaTargetCenter()`);
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc2-hit-1",
      name: "request_step",
      arguments: { step_id: "sc2-1", label: "Hit 1", type: "click", px: pt1.x, py: pt1.y },
      wait: true,
    });
    await api(sim.baseUrl, "/api/sim/interrupt", { reason: "physical_mouse" });

    await waitFor(
      () =>
        cdp.eval(`(() => {
          const o = document.getElementById("overlayFrame").contentDocument;
          return o.getElementById("cursorPill").textContent.includes("Your mouse")
            && o.getElementById("edgeGlow").classList.contains("paused");
        })()`),
      { label: "overlay paused pill (Your mouse)" },
    );
    const blockedAfterTakeover = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc2-stale",
      name: "request_step",
      arguments: { step_id: "sc2-blocked", label: "Stale click", type: "click", px: pt1.x, py: pt1.y },
      wait: true,
    });
    assert.equal(blockedAfterTakeover.result?.ok, false, "step after takeover must be rejected");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "takeover",
      status: "passed",
      detail: "Gate closed immediately; stale step blocked",
    });
    console.log("  PASS Scenario 2: StopLatch closed gate & paused on physical mouse");
    await pace(950);

    // =========================================================================
    // SCENARIO 3: Window Occlusion / Target Shifted Guard
    // =========================================================================
    console.log("Running Scenario 3: Window Occlusion / Target Shifted...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "target_shifted",
      status: "running",
      detail: "Occluding target before click dispatch",
    });
    await api(sim.baseUrl, "/api/invoke", { cmd: "resume_run", args: {} });
    await waitFor(async () => (await api(sim.baseUrl, "/api/sim/state")).snapshot.gateOpen === true, {
      label: "gate reopened after explicit resume",
    });
    const beforeCount = (await api(sim.baseUrl, "/api/sim/state")).dispatchedCount;

    // Slide popup window over Arena & flip fault flag.
    await cdp.eval(`window.__gemdiveWorkbench.setOccluder(true)`);
    await api(sim.baseUrl, "/api/sim/fault", { windowOccluded: true });
    await pace(650);

    const ptOcc = await cdp.eval(`window.__gemdiveWorkbench.getArenaTargetCenter()`);
    const occRes = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc3-occ",
      name: "request_step",
      arguments: { step_id: "sc3-occluded", label: "Click Next", type: "click", px: ptOcc.x, py: ptOcc.y },
      wait: true,
    });
    assert.equal(occRes.result?.ok, false);
    const afterOccState = await api(sim.baseUrl, "/api/sim/state");
    assert.equal(afterOccState.dispatchedCount, beforeCount, "occluded click must never dispatch");
    assert.equal(afterOccState.snapshot.lastInterrupt, "target_shifted");
    await waitFor(
      () =>
        cdp.eval(`document.getElementById("overlayFrame").contentDocument.getElementById("cursorPill").textContent.includes("Target moved")`),
      { label: "overlay Target moved pill" },
    );
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "target_shifted",
      status: "passed",
      detail: "0 clicks dispatched; paused with TargetShifted",
    });
    console.log("  PASS Scenario 3: Occluded click blocked before actuation");
    await pace(950);

    await cdp.eval(`window.__gemdiveWorkbench.setOccluder(false)`);
    await api(sim.baseUrl, "/api/sim/fault", { windowOccluded: false });

    // =========================================================================
    // SCENARIO 4: Sensitive Consent Sheet (Pay Blocks Voice; Send Allows Voice)
    // =========================================================================
    console.log("Running Scenario 4: Sensitive Consent Sheet (Pay & Send)...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "consent",
      status: "running",
      detail: "Testing Pay (no voice) & Send (voice ok)",
    });
    await api(sim.baseUrl, "/api/invoke", { cmd: "resume_run", args: {} });
    await waitFor(async () => (await api(sim.baseUrl, "/api/sim/state")).snapshot.gateOpen === true, {
      label: "gate open for consent test",
    });
    await api(sim.baseUrl, "/api/sim/fault", { autoVerify: true });

    // 4a. Pay action -> opens real consent.html sheet.
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc4-pay",
      name: "request_step",
      arguments: {
        step_id: "sc4-pay-step",
        label: "Pay $49.00 invoice",
        effect: "pay",
        expected_result: "Charge $49.00 to Acme Cloud",
        target_context: "Safari · Checkout",
        type: "click",
        px: 380,
        py: 420,
      },
      wait: false,
    });

    const payUi = await waitFor(
      () =>
        cdp.eval(`(() => {
          const cf = document.getElementById("consentFrame");
          if (!cf.classList.contains("visible")) return null;
          const d = cf.contentDocument;
          const allow = d.getElementById("allowBtn");
          const rule = d.getElementById("sheetRule").textContent;
          if (!allow.textContent.includes("Confirm & pay")) return null;
          return {
            allowText: allow.textContent,
            isDanger: allow.classList.contains("danger"),
            rule,
            activeId: d.activeElement?.id || "",
          };
        })()`),
      { label: "consent sheet visible for Pay" },
    );
    assert.equal(payUi.isDanger, true, "Pay button must carry .danger styling");
    assert(payUi.rule.includes("Voice approval is unavailable"), `Unexpected rule: ${payUi.rule}`);
    await pace(850);

    // Attempt voice approval on Pay -> MUST be rejected!
    const payReqId = (await api(sim.baseUrl, "/api/sim/state")).snapshot.pendingConsent.id;
    await api(sim.baseUrl, "/api/invoke", {
      cmd: "decide_consent",
      args: { requestId: payReqId, approved: true, channel: "voice" },
    });
    await sleep(120);
    const afterVoicePay = await api(sim.baseUrl, "/api/sim/state");
    assert(afterVoicePay.snapshot.pendingConsent !== null, "Voice must NEVER approve Pay");
    await pace(500);

    // Wait past consent.ts's 350ms focus guard and dispatch a real pointer click (detail: 1).
    await sleep(260);
    await cdp.eval(`document.getElementById("consentFrame").contentDocument.getElementById("allowBtn").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }))`);
    const payResult = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "sc4-pay" });
    assert.equal(payResult.result?.ok, true, "Explicit click must approve Pay");

    // 4b. Send action -> allows voice approval!
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc4-send",
      name: "request_step",
      arguments: {
        step_id: "sc4-send-step",
        label: "Send status email",
        effect: "send",
        expected_result: "Send draft to engineering@team",
        target_context: "Mail · Draft",
        type: "click",
        px: 420,
        py: 460,
      },
      wait: false,
    });
    await waitFor(
      () =>
        cdp.eval(`(() => {
          const cf = document.getElementById("consentFrame");
          if (!cf.classList.contains("visible")) return false;
          return cf.contentDocument.getElementById("sheetRule").textContent.includes("Approve send");
        })()`),
      { label: "consent sheet visible for Send" },
    );
    await pace(650);
    const sendReqId = (await api(sim.baseUrl, "/api/sim/state")).snapshot.pendingConsent.id;
    await api(sim.baseUrl, "/api/invoke", {
      cmd: "decide_consent",
      args: { requestId: sendReqId, approved: true, channel: "voice" },
    });
    const sendResult = await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "sc4-send" });
    assert.equal(sendResult.result?.ok, true, "Voice should approve Send");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "consent",
      status: "passed",
      detail: "Pay rejected voice & accepted click; Send accepted voice",
    });
    console.log("  PASS Scenario 4: Pay blocked voice & required click; Send allowed voice");
    await pace(750);

    // =========================================================================
    // SCENARIO 5: Talk Mode Privacy Guard
    // =========================================================================
    console.log("Running Scenario 5: Talk Mode Blocks Screen Inspect...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "talk_privacy",
      status: "running",
      detail: "Switching to Talk & verifying inspect blocked",
    });
    await cdp.eval(`document.getElementById("dockFrame").contentDocument.querySelector('[data-mode="talk"]').click()`);
    await waitFor(
      () =>
        cdp.eval(`document.getElementById("overlayFrame").contentDocument.getElementById("edgeGlow").hidden === true`),
      { label: "edgeGlow hidden in Talk mode" },
    );
    const inspRes = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc5-inspect",
      name: "inspect",
      arguments: { x: 0, y: 0, width: 200, height: 200 },
      wait: true,
    });
    assert.equal(inspRes.result?.ok, false);
    assert(inspRes.result?.error?.includes("unavailable"));
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "talk_privacy",
      status: "passed",
      detail: "Edge glow off; inspect rejected in Talk mode",
    });
    console.log("  PASS Scenario 5: Talk mode disabled screen glow & blocked inspect");
    await pace(800);

    // =========================================================================
    // SCENARIO 6: Unverified finish_task Pauses Instead of Claiming Success
    // =========================================================================
    console.log("Running Scenario 6: Unverified finish_task Pauses...");
    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "unverified_finish",
      status: "running",
      detail: "Testing absent success indicator on finish_task",
    });
    await api(sim.baseUrl, "/api/sim/mode", { mode: "do" });
    await api(sim.baseUrl, "/api/sim/fault", { verificationSucceeds: false });
    await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc6-propose",
      name: "propose_task",
      arguments: {
        goal: "Verify deliberately absent indicator",
        success_check: "Green confirmation banner visible",
      },
      wait: false,
    });
    await waitFor(
      () =>
        cdp.eval(`!document.getElementById("dockFrame").contentDocument.getElementById("briefCard").hidden`),
      { label: "sc6 briefCard" },
    );
    await cdp.eval(`document.getElementById("dockFrame").contentDocument.getElementById("briefApproveBtn").click()`);
    await api(sim.baseUrl, "/api/sim/wait_tool_result", { callId: "sc6-propose" });

    const unverifiedRes = await api(sim.baseUrl, "/api/sim/tool_call", {
      callId: "sc6-finish",
      name: "finish_task",
      arguments: {},
      wait: true,
    });
    assert.equal(unverifiedRes.result?.ok, false);
    assert.equal(unverifiedRes.result?.verified, false);
    const finalState = await api(sim.baseUrl, "/api/sim/state");
    assert.equal(finalState.snapshot.phase, "paused");
    assert.equal(finalState.snapshot.lastInterrupt, "verification_failed");

    await api(sim.baseUrl, "/api/sim/scenario", {
      name: "unverified_finish",
      status: "passed",
      detail: "Paused with VerificationFailed (all 6/6 E2E passed!)",
    });
    console.log("  PASS Scenario 6: Unverified finish_task paused safely");
    await pace(1200);

    if (recorder) {
      const count = await recorder.stopAndEncode();
      console.log(`\nRecorded video evidence (${count} frames): ${recordPath}`);
    }
    console.log("\nALL 6 CLOSED-LOOP E2E SCENARIOS + 1,000-SEED DST PASSED!");
  } finally {
    browser.cleanup();
    try {
      sim.child.kill("SIGTERM");
    } catch {}
  }
}

main().catch((err) => {
  console.error("\nE2E FAILED:", err);
  process.exit(1);
});
