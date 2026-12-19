use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use gemdive_core::{Event, InterruptReason, Mode};
use gemdive_sim::{SimEvent, SimRuntime, VIRTUAL_DISPLAY_HEIGHT, VIRTUAL_DISPLAY_WIDTH};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TAURI_SHIM_JS: &str = r#"
(() => {
  const callbacks = new Map();
  let nextCbId = 1;
  const eventListeners = new Map(); // eventName -> Map<eventId, cbId>
  let nextEventId = 1;

  window.__TAURI_INTERNALS__ = {
    transformCallback(callback, once = false) {
      const id = nextCbId++;
      callbacks.set(id, { callback, once });
      return id;
    },
    async invoke(cmd, args = {}) {
      if (cmd === "plugin:event|listen") {
        const eventId = nextEventId++;
        if (!eventListeners.has(args.event)) {
          eventListeners.set(args.event, new Map());
        }
        eventListeners.get(args.event).set(eventId, args.handler);
        return eventId;
      }
      if (cmd === "plugin:event|unlisten") {
        const m = eventListeners.get(args.event);
        if (m) m.delete(args.eventId);
        return null;
      }
      if (cmd === "plugin:event|emit" || cmd === "plugin:event|emit_to") {
        return null;
      }
      const res = await fetch("/api/invoke", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ cmd, args }),
      });
      if (!res.ok) throw new Error(`invoke ${cmd} failed: ${res.status}`);
      return await res.json();
    },
  };

  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener(event, eventId) {
      const m = eventListeners.get(event);
      if (m) m.delete(eventId);
    },
  };

  function dispatchEvent(eventName, payload) {
    const m = eventListeners.get(eventName);
    if (!m) return;
    for (const [id, cbId] of Array.from(m.entries())) {
      const entry = callbacks.get(cbId);
      if (!entry) continue;
      if (entry.once) {
        callbacks.delete(cbId);
        m.delete(id);
      }
      try {
        entry.callback({ event: eventName, id, payload });
      } catch (err) {
        console.error("tauri-shim listener error", eventName, err);
      }
    }
  }

  const sse = new EventSource("/api/events");
  window.__TAURI_SIM_SSE_READY__ = false;
  sse.onopen = () => {
    window.__TAURI_SIM_SSE_READY__ = true;
  };
  sse.onmessage = (ev) => {
    window.__TAURI_SIM_SSE_READY__ = true;
    try {
      const msg = JSON.parse(ev.data);
      if (msg.kind === "snapshot") {
        window.__TAURI_SIM_SNAPSHOT_SEEN__ = true;
        dispatchEvent("gemdive://snapshot", msg.snapshot);
      } else if (msg.kind === "cursor") {
        dispatchEvent("gemdive://cursor", msg.cursor);
      }
    } catch {}
  };
})();
"#;

const WORKBENCH_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>GemDive Closed-Loop E2E Workbench</title>
  <style>
    * { box-sizing: border-box; }
    html, body {
      margin: 0;
      padding: 0;
      width: 1280px;
      height: 800px;
      overflow: hidden;
      font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", system-ui, sans-serif;
      background:
        radial-gradient(circle at 18% 22%, rgba(56, 189, 248, 0.24), transparent 44%),
        radial-gradient(circle at 82% 76%, rgba(99, 102, 241, 0.26), transparent 46%),
        linear-gradient(135deg, #0b1120 0%, #111c33 52%, #0c1629 100%);
      color: #e2e8f0;
    }
    .menubar {
      position: fixed;
      top: 0; left: 0; right: 0;
      height: 28px;
      padding: 0 14px;
      display: flex;
      align-items: center;
      justify-content: space-between;
      background: rgba(15, 23, 42, 0.78);
      backdrop-filter: blur(12px);
      border-bottom: 1px solid rgba(148, 163, 184, 0.16);
      font-size: 12px;
      font-weight: 500;
      z-index: 20;
    }
    .menubar-left, .menubar-right { display: flex; align-items: center; gap: 14px; }
    .badge {
      padding: 2px 8px;
      border-radius: 999px;
      font-size: 11px;
      font-weight: 600;
      letter-spacing: 0.02em;
      background: rgba(14, 165, 233, 0.18);
      border: 1px solid rgba(56, 189, 248, 0.4);
      color: #7dd3fc;
    }
    .badge.ok { background: rgba(16, 185, 129, 0.18); border-color: rgba(52, 211, 153, 0.45); color: #6ee7b7; }
    .badge.warn { background: rgba(245, 158, 11, 0.22); border-color: rgba(251, 191, 36, 0.5); color: #fcd34d; }

    /* Simulated macOS Arena app window */
    .app-window {
      position: fixed;
      left: 44px;
      top: 128px;
      width: 472px;
      height: 644px;
      border-radius: 14px;
      overflow: hidden;
      background: #101623;
      border: 1px solid rgba(148, 163, 184, 0.26);
      box-shadow: 0 28px 64px rgba(0, 0, 0, 0.55);
      z-index: 10;
      display: flex;
      flex-direction: column;
    }
    .titlebar {
      height: 32px;
      background: #172133;
      border-bottom: 1px solid rgba(148, 163, 184, 0.16);
      display: flex;
      align-items: center;
      padding: 0 12px;
      gap: 8px;
      font-size: 12px;
      color: #94a3b8;
    }
    .dot { width: 11px; height: 11px; border-radius: 50%; }
    .dot.r { background: #ef4444; }
    .dot.y { background: #f59e0b; }
    .dot.g { background: #10b981; }
    .titlebar-label { margin-left: 8px; font-weight: 600; color: #cbd5e1; }
    #arenaFrame {
      width: 100%;
      flex: 1;
      border: 0;
      background: #101623;
    }

    /* Simulated occluding window (slides over Arena during Target Shifted test) */
    #occluder {
      position: fixed;
      left: 160px;
      top: 240px;
      width: 440px;
      height: 220px;
      border-radius: 14px;
      background: rgba(30, 41, 59, 0.96);
      border: 2px solid #f59e0b;
      box-shadow: 0 24px 56px rgba(0, 0, 0, 0.65);
      z-index: 15;
      display: none;
      flex-direction: column;
      overflow: hidden;
    }
    #occluder.visible { display: flex; }
    #occluder .occ-body {
      padding: 24px;
      font-size: 15px;
      line-height: 1.5;
      color: #fef3c7;
    }

    /* Live Telemetry & Verification Panel on the right */
    .telemetry-panel {
      position: fixed;
      right: 40px;
      top: 128px;
      width: 688px;
      height: 644px;
      border-radius: 14px;
      background: rgba(15, 23, 42, 0.86);
      backdrop-filter: blur(14px);
      border: 1px solid rgba(148, 163, 184, 0.22);
      box-shadow: 0 24px 60px rgba(0, 0, 0, 0.45);
      z-index: 10;
      display: flex;
      flex-direction: column;
      padding: 16px 18px;
      gap: 12px;
    }
    .panel-header {
      display: flex;
      justify-content: space-between;
      align-items: center;
      border-bottom: 1px solid rgba(148, 163, 184, 0.16);
      padding-bottom: 10px;
    }
    .panel-title { font-size: 14px; font-weight: 700; color: #f8fafc; letter-spacing: -0.01em; }
    .panel-sub { font-size: 11px; color: #94a3b8; }
    .state-grid {
      display: grid;
      grid-template-columns: repeat(3, 1fr);
      gap: 8px;
    }
    .kv {
      background: rgba(30, 41, 59, 0.72);
      border: 1px solid rgba(148, 163, 184, 0.14);
      border-radius: 9px;
      padding: 8px 10px;
    }
    .kv-k { font-size: 10px; text-transform: uppercase; letter-spacing: 0.06em; color: #94a3b8; }
    .kv-v { font-size: 13px; font-weight: 700; color: #f1f5f9; margin-top: 2px; font-variant-numeric: tabular-nums; }
    .kv-v.open { color: #34d399; }
    .kv-v.closed { color: #fbbf24; }

    .scenario-list {
      display: flex;
      flex-direction: column;
      gap: 6px;
    }
    .sc-item {
      display: flex;
      align-items: center;
      justify-content: space-between;
      padding: 7px 10px;
      border-radius: 8px;
      font-size: 12px;
      background: rgba(30, 41, 59, 0.55);
      border: 1px solid rgba(148, 163, 184, 0.12);
    }
    .sc-item.running { border-color: rgba(56, 189, 248, 0.65); background: rgba(14, 165, 233, 0.14); }
    .sc-item.passed { border-color: rgba(52, 211, 153, 0.45); background: rgba(16, 185, 129, 0.12); }
    .sc-item.failed { border-color: rgba(248, 113, 113, 0.65); background: rgba(239, 68, 68, 0.15); }
    .sc-name { font-weight: 600; color: #e2e8f0; }
    .sc-status { font-size: 11px; font-weight: 700; text-transform: uppercase; }
    .sc-item.passed .sc-status { color: #34d399; }
    .sc-item.running .sc-status { color: #38bdf8; }
    .sc-item.failed .sc-status { color: #f87171; }
    .sc-item.pending .sc-status { color: #64748b; }

    .log-box {
      flex: 1;
      background: rgba(2, 6, 23, 0.72);
      border: 1px solid rgba(148, 163, 184, 0.14);
      border-radius: 9px;
      padding: 10px;
      overflow: hidden;
      font-family: "SF Mono", ui-monospace, monospace;
      font-size: 10.5px;
      line-height: 1.45;
      color: #cbd5e1;
      display: flex;
      flex-direction: column;
      justify-content: flex-end;
      gap: 3px;
    }
    .log-line { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
    .log-in { color: #7dd3fc; }
    .log-out { color: #6ee7b7; }
    .log-guard { color: #fcd34d; }

    /* Real GemDive Dock Island iframe — frosted glass backing mirrors macOS NSVisualEffectView */
    #dockFrame {
      position: fixed;
      top: 34px;
      left: 50%;
      transform: translateX(-50%);
      width: 604px;
      height: 76px;
      border: 0;
      border-radius: 22px;
      background: rgba(11, 18, 32, 0.86);
      backdrop-filter: blur(24px) saturate(1.35);
      box-shadow: 0 22px 54px rgba(0, 0, 0, 0.55);
      z-index: 40;
      pointer-events: auto;
      transition: width 140ms ease, height 140ms ease;
    }

    /* Real GemDive Overlay iframe (edge glow + gliding cursor + pills) */
    #overlayFrame {
      position: fixed;
      inset: 0;
      width: 1280px;
      height: 800px;
      border: 0;
      background: transparent;
      pointer-events: none;
      z-index: 50;
    }

    /* Real GemDive Consent Sheet iframe */
    #consentFrame {
      position: fixed;
      top: 230px;
      left: 50%;
      transform: translateX(-50%);
      width: 472px;
      height: 370px;
      border: 0;
      border-radius: 16px;
      background: transparent;
      box-shadow: 0 32px 72px rgba(0, 0, 0, 0.65);
      z-index: 60;
      display: none;
    }
    #consentFrame.visible { display: block; }

    /* Click ripple effect so video viewers see exact click landings */
    .click-ripple {
      position: fixed;
      width: 26px;
      height: 26px;
      margin-left: -13px;
      margin-top: -13px;
      border-radius: 50%;
      border: 3px solid #34d399;
      box-shadow: 0 0 18px rgba(52, 211, 153, 0.8);
      pointer-events: none;
      z-index: 55;
      animation: ripple 420ms ease-out forwards;
    }
    @keyframes ripple {
      0% { transform: scale(0.4); opacity: 1; }
      100% { transform: scale(2.1); opacity: 0; }
    }
  </style>
</head>
<body>
  <div class="menubar">
    <div class="menubar-left">
      <strong>GemDive · Closed-Loop E2E Harness</strong>
      <span class="badge" id="bannerBadge">Booting Rust SimRuntime…</span>
    </div>
    <div class="menubar-right">
      <span id="dstBadge" class="badge ok">DST 2,000 seeds · 500k events · 0 violations</span>
      <span>1280×800 Virtual Display</span>
    </div>
  </div>

  <div class="app-window" id="arenaWindow">
    <div class="titlebar">
      <span class="dot r"></span><span class="dot y"></span><span class="dot g"></span>
      <span class="titlebar-label">GemDive Arena — docs/arena.html (Real Target App)</span>
    </div>
    <iframe id="arenaFrame" src="/docs/arena.html"></iframe>
  </div>

  <div id="occluder">
    <div class="titlebar">
      <span class="dot r"></span><span class="dot y"></span><span class="dot g"></span>
      <span class="titlebar-label">Unexpected Popup Window (Occlusion Fault Injection)</span>
    </div>
    <div class="occ-body">
      <strong>Window shifted over target!</strong><br/>
      GemDive's observation guard detects the changed window/target before dispatching any click and immediately pauses with <code>TargetShifted</code>.
    </div>
  </div>

  <aside class="telemetry-panel">
    <div class="panel-header">
      <div>
        <div class="panel-title">Live Rust Core + WebSocket Oracle</div>
        <div class="panel-sub">Real TaskController · StopLatch · LiveSession WS · Production UI</div>
      </div>
      <span class="badge" id="phaseBadge">IDLE</span>
    </div>
    <div class="state-grid">
      <div class="kv"><div class="kv-k">Mode</div><div class="kv-v" id="kvMode">talk</div></div>
      <div class="kv"><div class="kv-k">Input Gate</div><div class="kv-v closed" id="kvGate">CLOSED</div></div>
      <div class="kv"><div class="kv-k">Epoch / Rev</div><div class="kv-v" id="kvEpoch">e1 · r0</div></div>
      <div class="kv"><div class="kv-k">Verified Steps</div><div class="kv-v" id="kvSteps">0</div></div>
      <div class="kv"><div class="kv-k">Consent Sheet</div><div class="kv-v" id="kvConsent">None</div></div>
      <div class="kv"><div class="kv-k">Interrupt</div><div class="kv-v" id="kvInterrupt">—</div></div>
    </div>

    <div class="scenario-list" id="scenarioList">
      <div class="sc-item pending" data-sc="speed_grid"><span class="sc-name">1. Speed Grid 10/10 + Plan Approval</span><span class="sc-status">PENDING</span></div>
      <div class="sc-item pending" data-sc="takeover"><span class="sc-name">2. Physical Mouse Takeover (StopLatch)</span><span class="sc-status">PENDING</span></div>
      <div class="sc-item pending" data-sc="target_shifted"><span class="sc-name">3. Window Occlusion / Target Shifted</span><span class="sc-status">PENDING</span></div>
      <div class="sc-item pending" data-sc="consent"><span class="sc-name">4. Pay Blocks Voice · Send Allows Voice</span><span class="sc-status">PENDING</span></div>
      <div class="sc-item pending" data-sc="talk_privacy"><span class="sc-name">5. Talk Mode Blocks Screen Inspect</span><span class="sc-status">PENDING</span></div>
      <div class="sc-item pending" data-sc="unverified_finish"><span class="sc-name">6. Unverified finish_task Pauses</span><span class="sc-status">PENDING</span></div>
    </div>

    <div class="log-box" id="logBox"></div>
  </aside>

  <iframe id="dockFrame" src="/ui/dock.html" allowtransparency="true"></iframe>
  <iframe id="overlayFrame" src="/ui/overlay.html" allowtransparency="true"></iframe>
  <iframe id="consentFrame" src="/ui/consent.html" allowtransparency="true"></iframe>

  <script>
    const logBox = document.getElementById("logBox");
    const dockFrame = document.getElementById("dockFrame");
    const consentFrame = document.getElementById("consentFrame");
    const arenaFrame = document.getElementById("arenaFrame");
    const bannerBadge = document.getElementById("bannerBadge");
    const phaseBadge = document.getElementById("phaseBadge");

    function syncDockFrameSize() {
      const doc = dockFrame.contentDocument;
      const island = doc && doc.getElementById("island");
      if (!island) return;
      const r = island.getBoundingClientRect();
      if (r.width > 100 && r.height > 40) {
        dockFrame.style.width = `${Math.ceil(r.width)}px`;
        dockFrame.style.height = `${Math.ceil(r.height)}px`;
      }
    }
    setInterval(syncDockFrameSize, 60);

    function appendLog(direction, summary) {
      const div = document.createElement("div");
      div.className = `log-line log-${direction}`;
      const prefix = direction === "in" ? "WS ◀" : direction === "out" ? "WS ▶" : "GUARD";
      div.textContent = `[${prefix}] ${summary}`;
      logBox.appendChild(div);
      while (logBox.children.length > 10) logBox.removeChild(logBox.firstChild);
    }

    function spawnRipple(x, y) {
      const el = document.createElement("div");
      el.className = "click-ripple";
      el.style.left = `${x}px`;
      el.style.top = `${y}px`;
      document.body.appendChild(el);
      setTimeout(() => el.remove(), 460);
    }

    window.__gemdiveWorkbench = {
      setTitle(text) {
        const el = document.querySelector(".menubar-left strong");
        if (el) el.textContent = text;
      },
      setScenarios(items) {
        const list = document.getElementById("scenarioList");
        list.replaceChildren();
        for (const it of items) {
          const row = document.createElement("div");
          row.className = "sc-item pending";
          row.dataset.sc = it.id;
          const name = document.createElement("span");
          name.className = "sc-name";
          name.textContent = it.label;
          const status = document.createElement("span");
          status.className = "sc-status";
          status.textContent = "PENDING";
          row.append(name, status);
          list.appendChild(row);
        }
      },
      collectArenaElements() {
        const rect = arenaFrame.getBoundingClientRect();
        const doc = arenaFrame.contentDocument;
        if (!doc) return [];
        const out = [];
        const pushEl = (el, label) => {
          const br = el.getBoundingClientRect();
          out.push({
            id: out.length + 1,
            label,
            rect: {
              x: Math.round(rect.left + br.left),
              y: Math.round(rect.top + br.top),
              width: Math.round(br.width),
              height: Math.round(br.height),
            },
          });
        };
        const restart = doc.querySelector("#restart");
        if (restart) pushEl(restart, "Restart");
        const target = doc.querySelector("main button.target");
        if (target) pushEl(target, "Green Target (Hit)");
        const buttons = Array.from(doc.querySelectorAll("main button"));
        for (let i = 0; i < buttons.length && out.length < 10; i++) {
          if (buttons[i] === target) continue;
          if (i % 7 === 0) pushEl(buttons[i], `Cell ${i + 1}`);
        }
        return out;
      },
      setOccluder(visible) {
        document.getElementById("occluder").classList.toggle("visible", Boolean(visible));
      },
      setDstSummary(text) {
        document.getElementById("dstBadge").textContent = text;
      },
      getArenaTargetCenter() {
        const rect = arenaFrame.getBoundingClientRect();
        const doc = arenaFrame.contentDocument;
        const btn = doc && doc.querySelector("main button.target");
        if (!btn) return null;
        const br = btn.getBoundingClientRect();
        return {
          x: Math.round(rect.left + br.left + br.width / 2),
          y: Math.round(rect.top + br.top + br.height / 2),
        };
      },
      getArenaOutput() {
        const doc = arenaFrame.contentDocument;
        const out = doc && doc.querySelector("output");
        return out ? out.textContent : "";
      },
      resetArena() {
        const doc = arenaFrame.contentDocument;
        const btn = doc && doc.querySelector("#restart");
        if (btn) btn.click();
      },
    };

    const sse = new EventSource("/api/events");
    window.__workbenchSseReady = false;
    sse.onopen = () => { window.__workbenchSseReady = true; };
    sse.onmessage = async (ev) => {
      window.__workbenchSseReady = true;
      const msg = JSON.parse(ev.data);
      if (msg.kind === "snapshot") {
        const s = msg.snapshot;
        document.getElementById("kvMode").textContent = s.mode;
        const gateEl = document.getElementById("kvGate");
        gateEl.textContent = s.gateOpen ? "OPEN" : "CLOSED";
        gateEl.className = `kv-v ${s.gateOpen ? "open" : "closed"}`;
        document.getElementById("kvEpoch").textContent = `e${s.epoch} · r${s.revision}`;
        document.getElementById("kvSteps").textContent = String(s.completedSteps);
        document.getElementById("kvConsent").textContent = s.pendingConsent
          ? s.pendingConsent.proposal.effect.toUpperCase()
          : "None";
        document.getElementById("kvInterrupt").textContent = s.lastInterrupt || "—";
        phaseBadge.textContent = s.phase.toUpperCase();
        phaseBadge.className = `badge ${s.phase === "verified" ? "ok" : s.phase === "paused" ? "warn" : ""}`;
        consentFrame.classList.toggle("visible", Boolean(s.pendingConsent));
      } else if (msg.kind === "protocol") {
        appendLog(msg.direction, msg.summary);
      } else if (msg.kind === "scenario") {
        bannerBadge.textContent = `${msg.name}: ${msg.detail}`;
        bannerBadge.className = `badge ${msg.status === "passed" ? "ok" : msg.status === "failed" ? "warn" : ""}`;
        const row = document.querySelector(`.sc-item[data-sc="${msg.name}"]`);
        if (row) {
          row.className = `sc-item ${msg.status}`;
          row.querySelector(".sc-status").textContent = msg.status.toUpperCase();
        }
      } else if (msg.kind === "dispatch") {
        let ok = true;
        if (msg.action && msg.action.type === "click" && msg.action.at) {
          const { x, y } = msg.action.at;
          spawnRipple(x, y);
          const rect = arenaFrame.getBoundingClientRect();
          if (x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom) {
            const doc = arenaFrame.contentDocument;
            const localX = x - rect.left;
            const localY = y - rect.top;
            const el = doc && doc.elementFromPoint(localX, localY);
            if (el) {
              el.click();
            } else {
              ok = false;
            }
          }
        }
        await fetch("/api/sim/ack", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ stepId: msg.step_id, ok }),
        });
      }
    };
  </script>
</body>
</html>
"##;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut port: u16 = 4173;
    let mut repo_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut glide = true;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" if i + 1 < args.len() => {
                port = args[i + 1].parse().expect("valid port");
                i += 2;
            }
            "--repo-root" if i + 1 < args.len() => {
                repo_root = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--no-glide" => {
                glide = false;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let rt = Arc::new(
        SimRuntime::start(false, glide)
            .await
            .expect("failed to start SimRuntime"),
    );
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("bind failed");
    let actual_port = listener.local_addr().unwrap().port();
    println!("GEMDIVE_SIM_READY http://127.0.0.1:{actual_port}");

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let rt = Arc::clone(&rt);
        let root = repo_root.clone();
        tokio::spawn(async move {
            let _ = handle_conn(stream, rt, root).await;
        });
    }
}

async fn handle_conn(
    mut stream: TcpStream,
    rt: Arc<SimRuntime>,
    repo_root: PathBuf,
) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if buf.len() > 65_536 {
            return Ok(());
        }
    }

    let (method, path, content_length) = {
        let header_str = String::from_utf8_lossy(&buf[..header_end]);
        let mut lines = header_str.lines();
        let req_line = lines.next().unwrap_or("");
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("GET").to_string();
        let raw_path = parts.next().unwrap_or("/");
        let path = raw_path.split('?').next().unwrap_or("/").to_string();
        let mut content_length: usize = 0;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    content_length = v.trim().parse().unwrap_or(0);
                }
            }
        }
        (method, path, content_length)
    };
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = &buf[header_end..header_end.min(buf.len()) + content_length.min(buf.len() - header_end)];

    if method == "GET" && path == "/api/events" {
        return handle_sse(stream, rt).await;
    }

    if method == "POST" && path == "/api/invoke" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let cmd = payload.get("cmd").and_then(Value::as_str).unwrap_or("");
        let args = payload.get("args").cloned().unwrap_or(Value::Null);
        let result = rt.invoke_tauri(cmd, &args);
        return write_json(&mut stream, 200, &result).await;
    }

    if method == "GET" && path == "/api/sim/state" {
        let state = json!({
            "snapshot": rt.enriched_snapshot(),
            "dispatchedCount": rt.desktop.dispatched_log.lock().unwrap().len(),
            "protocolFrames": rt.peer.received_frames().len(),
            "openedUrls": rt.desktop.opened_urls.lock().unwrap().clone(),
            "openedApps": rt.desktop.opened_apps.lock().unwrap().clone(),
            "clipboardText": rt.desktop.clipboard_text.lock().unwrap().clone(),
            "memories": rt.memory.list_memories(50).unwrap_or_default(),
            "skills": rt.memory.list_skills(50).unwrap_or_default(),
            "display": { "width": VIRTUAL_DISPLAY_WIDTH, "height": VIRTUAL_DISPLAY_HEIGHT },
        });
        return write_json(&mut stream, 200, &state).await;
    }

    if method == "GET" && path == "/api/sim/live_tools" {
        let tools = rt.live_tool_declarations().await;
        return write_json(&mut stream, 200, &json!({ "count": tools.len(), "tools": tools })).await;
    }

    if method == "POST" && path == "/api/sim/tool_call" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let call_id = payload
            .get("callId")
            .and_then(Value::as_str)
            .unwrap_or("call-1")
            .to_string();
        let name = payload
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let args = payload.get("arguments").cloned().unwrap_or_else(|| json!({}));
        let wait = payload.get("wait").and_then(Value::as_bool).unwrap_or(false);
        rt.peer.send_tool_call(&call_id, &name, args);
        if wait {
            let res = rt
                .peer
                .wait_for_tool_result(&call_id, std::time::Duration::from_secs(12))
                .await
                .unwrap_or_else(|| json!({"timeout": true}));
            return write_json(&mut stream, 200, &res).await;
        }
        return write_json(&mut stream, 200, &json!({"queued": true, "callId": call_id})).await;
    }

    if method == "POST" && path == "/api/sim/wait_tool_result" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let call_id = payload
            .get("callId")
            .and_then(Value::as_str)
            .unwrap_or("call-1");
        let res = rt
            .peer
            .wait_for_tool_result(call_id, std::time::Duration::from_secs(12))
            .await
            .unwrap_or_else(|| json!({"timeout": true}));
        return write_json(&mut stream, 200, &res).await;
    }

    if method == "POST" && path == "/api/sim/transcript" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let id = payload.get("id").and_then(Value::as_str).unwrap_or("t-1");
        let source = payload.get("source").and_then(Value::as_str).unwrap_or("user");
        let text = payload.get("text").and_then(Value::as_str).unwrap_or("");
        rt.peer.send_transcript(id, source, text);
        return write_json(&mut stream, 200, &json!({"ok": true})).await;
    }

    if method == "POST" && path == "/api/sim/fault" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        if let Some(v) = payload.get("windowOccluded").and_then(Value::as_bool) {
            rt.desktop.window_occluded.store(v, Ordering::Release);
        }
        if let Some(v) = payload.get("targetShifted").and_then(Value::as_bool) {
            rt.desktop.target_shifted.store(v, Ordering::Release);
        }
        if let Some(v) = payload.get("secureInput").and_then(Value::as_bool) {
            rt.desktop.secure_input.store(v, Ordering::Release);
        }
        if let Some(v) = payload.get("verificationSucceeds").and_then(Value::as_bool) {
            rt.desktop.verification_succeeds.store(v, Ordering::Release);
        }
        if let Some(v) = payload.get("autoVerify").and_then(Value::as_bool) {
            rt.desktop.auto_verify_dispatches.store(v, Ordering::Release);
        }
        return write_json(&mut stream, 200, &json!({"ok": true})).await;
    }

    if method == "POST" && path == "/api/sim/interrupt" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let reason = match payload.get("reason").and_then(Value::as_str) {
            Some("escape") => InterruptReason::Escape,
            Some("stop_button") => InterruptReason::StopButton,
            Some("physical_key") => InterruptReason::PhysicalKey,
            Some("target_shifted") => InterruptReason::TargetShifted,
            _ => InterruptReason::PhysicalMouse,
        };
        let epoch = rt.handle.interrupt_now(reason);
        return write_json(&mut stream, 200, &json!({"ok": true, "epoch": epoch})).await;
    }

    if method == "POST" && path == "/api/sim/mode" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let mode = match payload.get("mode").and_then(Value::as_str) {
            Some("talk") => Mode::Talk,
            Some("watch") => Mode::Watch,
            _ => Mode::Do,
        };
        let mut rx = rt.handle.subscribe();
        rt.handle.send(Event::SetMode(mode));
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            rx.wait_for(|s| s.mode == mode && !s.standby),
        )
        .await;
        return write_json(&mut stream, 200, &json!({"ok": true, "mode": mode})).await;
    }

    if method == "POST" && path == "/api/sim/connect_mcp" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let name = payload.get("name").and_then(Value::as_str).unwrap_or("workspace");
        if let Some(url) = payload.get("url").and_then(Value::as_str) {
            let mut headers = std::collections::HashMap::new();
            if let Some(map) = payload.get("headers").and_then(Value::as_object) {
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        headers.insert(k.clone(), s.to_string());
                    }
                }
            }
            return match rt.connect_mcp_http_server(name, url, headers).await {
                Ok(count) => write_json(&mut stream, 200, &json!({"ok": true, "transport": "http", "tools": count})).await,
                Err(err) => write_json(&mut stream, 200, &json!({"ok": false, "error": err})).await,
            };
        }
        let command = payload.get("command").and_then(Value::as_str).unwrap_or("node");
        let args: Vec<String> = payload
            .get("args")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        return match rt.connect_mcp_server(name, command, args).await {
            Ok(count) => write_json(&mut stream, 200, &json!({"ok": true, "transport": "stdio", "tools": count})).await,
            Err(err) => write_json(&mut stream, 200, &json!({"ok": false, "error": err})).await,
        };
    }

    if method == "POST" && path == "/api/sim/ui_elements" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let elems: Vec<gemdive_core::ElementMarker> = payload
            .get("elements")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        *rt.desktop.ui_elements.lock().unwrap() = elems;
        return write_json(&mut stream, 200, &json!({"ok": true})).await;
    }

    if method == "POST" && path == "/api/sim/scenario" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
        let status = payload.get("status").and_then(Value::as_str).unwrap_or("running");
        let detail = payload.get("detail").and_then(Value::as_str).unwrap_or("");
        rt.emit_scenario(name, status, detail);
        return write_json(&mut stream, 200, &json!({"ok": true})).await;
    }

    if method == "POST" && path == "/api/sim/ack" {
        let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let step_id = payload.get("stepId").and_then(Value::as_str).unwrap_or("");
        let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(true);
        let delivered = rt.ack_browser_dispatch(step_id, ok);
        return write_json(&mut stream, 200, &json!({"delivered": delivered})).await;
    }

    if method == "GET" && (path == "/" || path == "/workbench") {
        return write_response(&mut stream, 200, "text/html; charset=utf-8", WORKBENCH_HTML.as_bytes()).await;
    }

    if method == "GET" && path == "/tauri-shim.js" {
        return write_response(
            &mut stream,
            200,
            "application/javascript; charset=utf-8",
            TAURI_SHIM_JS.as_bytes(),
        )
        .await;
    }

    if method == "GET" && path == "/docs/arena.html" {
        let file = repo_root.join("docs/arena.html");
        return serve_file(&mut stream, &file, false).await;
    }

    if method == "GET" && path.starts_with("/ui/") {
        let rel = path.trim_start_matches("/ui/");
        if rel.contains("..") {
            return write_response(&mut stream, 403, "text/plain", b"forbidden").await;
        }
        let file = repo_root.join("ui/dist").join(rel);
        let inject_shim = rel.ends_with(".html");
        return serve_file(&mut stream, &file, inject_shim).await;
    }

    write_response(&mut stream, 404, "text/plain", b"not found").await
}

async fn handle_sse(mut stream: TcpStream, rt: Arc<SimRuntime>) -> std::io::Result<()> {
    // Subscribe BEFORE reading the initial snapshot so events emitted during
    // header/initial writes are never dropped.
    let mut rx = rt.events_tx.subscribe();
    let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n";
    stream.write_all(header.as_bytes()).await?;

    // Immediately push current snapshot.
    let init = SimEvent::Snapshot {
        snapshot: Box::new(rt.enriched_snapshot()),
    };
    let line = format!("data: {}\n\n", serde_json::to_string(&init).unwrap_or_default());
    stream.write_all(line.as_bytes()).await?;

    loop {
        match rx.recv().await {
            Ok(ev) => {
                let data = format!("data: {}\n\n", serde_json::to_string(&ev).unwrap_or_default());
                if stream.write_all(data.as_bytes()).await.is_err() {
                    break;
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
    Ok(())
}

async fn serve_file(stream: &mut TcpStream, path: &Path, inject_shim: bool) -> std::io::Result<()> {
    let Ok(bytes) = std::fs::read(path) else {
        return write_response(stream, 404, "text/plain", b"file not found").await;
    };
    let mime = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "m4a" => "audio/mp4",
        "json" => "application/json",
        _ => "application/octet-stream",
    };
    if inject_shim {
        let html = String::from_utf8_lossy(&bytes);
        let injected = html.replacen("<head>", "<head>\n    <script src=\"/tauri-shim.js\"></script>", 1);
        return write_response(stream, 200, mime, injected.as_bytes()).await;
    }
    write_response(stream, 200, mime, &bytes).await
}

async fn write_json(stream: &mut TcpStream, status: u16, v: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(v).unwrap_or_else(|_| b"null".to_vec());
    write_response(stream, status, "application/json", &body).await
}

async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    Ok(())
}
