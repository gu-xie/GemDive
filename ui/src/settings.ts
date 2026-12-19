import "./settings.css";
import { listen } from "@tauri-apps/api/event";
import brandWhite from "@brand/svg/gemdive-white.svg";
import { bridge } from "./bridge";
import { VOICE_PRESETS } from "./voices";
import type {
  AppSettings,
  DiagnosticsStatus,
  HotkeyMode,
  LiveModelId,
  TelemetrySnapshot,
  UpdateInfo,
  UpdateProgress,
} from "./types";

const VOICES: Array<[string, string]> = VOICE_PRESETS.map((v) => [v.name, v.trait]);

const STAGE_LABELS: Record<string, string> = {
  live_connect: "Live connect",
  first_audio: "First audio",
  first_transcript: "First transcript",
  tool_call: "Tool call",
  local_cmd: "Local cmd",
  hotkey: "Hotkey",
  interrupt: "Interrupt",
  audio: "Audio",
  live_event: "Live WS",
  dispatch: "Dispatch",
  hydrogen: "Hydrogen",
  decision2: "Decision 2",
  crash: "Crash",
  desktop_safety: "Safety",
};

(document.getElementById("settingsLogo") as HTMLImageElement).src = brandWhite;

const tabButtons = Array.from(document.querySelectorAll<HTMLButtonElement>(".tab"));
const panels: Record<string, HTMLElement> = {
  general: document.getElementById("tab-general")!,
  voice: document.getElementById("tab-voice")!,
  tools: document.getElementById("tab-tools")!,
  telemetry: document.getElementById("tab-telemetry")!,
};

const mcpList = document.getElementById("mcpList")!;
const skillsList = document.getElementById("skillsList")!;
const memoriesList = document.getElementById("memoriesList")!;
const reloadMcpBtn = document.getElementById("reloadMcpBtn") as HTMLButtonElement;
const refreshToolsBtn = document.getElementById("refreshToolsBtn") as HTMLButtonElement;

const hotkeyButtons = Array.from(document.querySelectorAll<HTMLButtonElement>("[data-hotkey]"));
const shortcutSelect = document.getElementById("shortcutSelect") as HTMLSelectElement;
const hotkeyStatus = document.getElementById("hotkeyStatus")!;
const autoHideToggle = document.getElementById("autoHideToggle") as HTMLInputElement;
const autoHideDelayRow = document.getElementById("autoHideDelayRow")!;
const allowScreenshotsToggle = document.getElementById("allowScreenshotsToggle") as HTMLInputElement;
const delayButtons = Array.from(document.querySelectorAll<HTMLButtonElement>("[data-delay]"));
const voiceEnabledToggle = document.getElementById("voiceEnabledToggle") as HTMLInputElement;
const voiceVolume = document.getElementById("voiceVolume") as HTMLInputElement;
const voiceVolumeVal = document.getElementById("voiceVolumeVal")!;
const testSpeakerBtn = document.getElementById("testSpeakerBtn") as HTMLButtonElement;
const audioTestStatus = document.getElementById("audioTestStatus")!;
const greetToggle = document.getElementById("greetToggle") as HTMLInputElement;
const voiceSelect = document.getElementById("voiceSelect") as HTMLSelectElement;
const langSelect = document.getElementById("langSelect") as HTMLSelectElement;
const modelButtons = Array.from(document.querySelectorAll<HTMLButtonElement>("[data-model]"));
const thinkingButtons = Array.from(document.querySelectorAll<HTMLButtonElement>("[data-thinking]"));
const localPlanner = document.getElementById("localPlanner") as HTMLInputElement;
const promptExtra = document.getElementById("promptExtra") as HTMLTextAreaElement;
const saveNote = document.getElementById("saveNote")!;

const telUsage = document.getElementById("telUsage")!;
const statsGrid = document.getElementById("statsGrid")!;
const logBody = document.getElementById("logBody")!;
const persistTelemetryToggle = document.getElementById("persistTelemetryToggle") as HTMLInputElement;
const crashBanner = document.getElementById("crashBanner")!;
const crashBannerTitle = document.getElementById("crashBannerTitle")!;
const crashBannerMeta = document.getElementById("crashBannerMeta")!;
const crashBannerDetail = document.getElementById("crashBannerDetail")!;
const diagStatusText = document.getElementById("diagStatusText")!;
const exportDiagBtn = document.getElementById("exportDiagBtn") as HTMLButtonElement;
const revealLogsBtn = document.getElementById("revealLogsBtn") as HTMLButtonElement;

const settingsVersion = document.getElementById("settingsVersion")!;
const updateStatus = document.getElementById("updateStatus")!;
const checkUpdateBtn = document.getElementById("checkUpdateBtn") as HTMLButtonElement;
const updateBox = document.getElementById("updateBox")!;
const updateTitle = document.getElementById("updateTitle")!;
const updateDate = document.getElementById("updateDate")!;
const releaseNotes = document.getElementById("releaseNotes")!;
const updateProgressWrap = document.getElementById("updateProgressWrap")!;
const updateProgressBar = document.getElementById("updateProgressBar")!;
const installUpdateBtn = document.getElementById("installUpdateBtn") as HTMLButtonElement;
const updateMeta = document.getElementById("updateMeta")!;

for (const [name, trait] of VOICES) {
  const opt = document.createElement("option");
  opt.value = name;
  opt.textContent = `${name} — ${trait}`;
  voiceSelect.appendChild(opt);
}

let current: AppSettings = {
  hotkeyMode: "toggle",
  hotkeyShortcut: "Control+Space",
  autoHideDock: true,
  autoHideDelayMs: 4000,
  allowScreenshots: false,
  persistTelemetry: true,
  voiceEnabled: true,
  voiceVolume: 1,
  voiceName: "Fola",
  voiceLanguage: "en-US",
  thinkingLevel: "minimal",
  greetOnConnect: true,
  localPlanner: "",
  systemPromptExtra: "",
  defaultModel: "live-1",
};
let latestTel: TelemetrySnapshot = { stats: [], events: [] };
let saveTimer: number | null = null;

function selectTab(tab: string): void {
  const key = panels[tab] ? tab : "general";
  for (const btn of tabButtons) {
    btn.setAttribute("aria-selected", String(btn.dataset.tab === key));
  }
  for (const [k, el] of Object.entries(panels)) {
    el.hidden = k !== key;
  }
  if (key === "telemetry") {
    void refreshTelemetry();
  } else if (key === "tools") {
    void refreshToolsPanel();
  }
}

function renderSettings(s: AppSettings): void {
  current = s;
  for (const btn of hotkeyButtons) {
    btn.setAttribute("aria-pressed", String(btn.dataset.hotkey === s.hotkeyMode));
  }
  shortcutSelect.value = s.hotkeyShortcut || "Control+Space";
  autoHideToggle.checked = s.autoHideDock;
  autoHideDelayRow.classList.toggle("disabled", !s.autoHideDock);
  allowScreenshotsToggle.checked = Boolean(s.allowScreenshots);
  persistTelemetryToggle.checked = s.persistTelemetry !== false;
  for (const btn of delayButtons) {
    btn.setAttribute("aria-pressed", String(Number(btn.dataset.delay) === s.autoHideDelayMs));
  }
  voiceEnabledToggle.checked = s.voiceEnabled;
  const pct = Math.round(s.voiceVolume * 100);
  voiceVolume.value = String(pct);
  voiceVolumeVal.textContent = `${pct}%`;
  greetToggle.checked = s.greetOnConnect;
  voiceSelect.value = VOICES.some(([n]) => n === s.voiceName) ? s.voiceName : "Fola";
  langSelect.value = s.voiceLanguage;
  for (const btn of modelButtons) {
    btn.setAttribute("aria-pressed", String(btn.dataset.model === s.defaultModel));
  }
  for (const btn of thinkingButtons) {
    btn.setAttribute("aria-pressed", String(btn.dataset.thinking === s.thinkingLevel));
  }
  if (document.activeElement !== localPlanner) localPlanner.value = s.localPlanner;
  if (document.activeElement !== promptExtra) {
    promptExtra.value = s.systemPromptExtra;
  }
}

async function persist(patch: Partial<AppSettings>): Promise<void> {
  current = { ...current, ...patch };
  renderSettings(current);
  const saved = await bridge.updateSettings(current);
  current = saved;
  saveNote.textContent = "Saved ✓";
  if (saveTimer !== null) window.clearTimeout(saveTimer);
  saveTimer = window.setTimeout(() => {
    saveNote.textContent = "Changes save automatically.";
  }, 1500);
}

function fmtMs(v: number | null): string {
  if (v === null) return "—";
  return v >= 1000 ? `${(v / 1000).toFixed(2)}s` : `${v}ms`;
}

function fmtTime(ms: number): string {
  const d = new Date(ms);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const ss = String(d.getSeconds()).padStart(2, "0");
  const mmm = String(d.getMilliseconds()).padStart(3, "0");
  return `${hh}:${mm}:${ss}.${mmm}`;
}

function renderTelemetry(snap: TelemetrySnapshot): void {
  latestTel = snap;
  const order = [
    "live_connect",
    "first_audio",
    "first_transcript",
    "tool_call",
    "dispatch",
    "decision2",
    "hydrogen",
    "interrupt",
  ];
  const byCat = new Map(snap.stats.map((s) => [s.category, s]));
  const cards = order.map((cat) => {
    const st = byCat.get(cat);
    const card = document.createElement("div");
    card.className = `stat-card${st && st.errors > 0 ? " has-err" : ""}`;
    const name = document.createElement("div");
    name.className = "stat-name mono";
    const left = document.createElement("span");
    left.textContent = STAGE_LABELS[cat] ?? cat;
    const right = document.createElement("span");
    right.textContent = st ? (st.errors ? `${st.count} (${st.errors} err)` : `n=${st.count}`) : "n=0";
    name.append(left, right);

    const main = document.createElement("div");
    main.className = "stat-main mono";
    main.textContent = st ? fmtMs(st.lastMs) : "—";

    const sub = document.createElement("div");
    sub.className = "stat-sub mono";
    sub.textContent = st
      ? `avg ${fmtMs(st.avgMs)} · p50 ${fmtMs(st.p50Ms)} · p95 ${fmtMs(st.p95Ms)}`
      : "No samples yet";
    card.append(name, main, sub);
    return card;
  });
  statsGrid.replaceChildren(...cards);

  if (snap.events.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty";
    empty.textContent =
      "No telemetry events yet — press ⌃ Space or connect to measure response times.";
    logBody.replaceChildren(empty);
    return;
  }

  logBody.replaceChildren(
    ...snap.events.map((ev) => {
      const row = document.createElement("div");
      row.className = `log-row${ev.ok ? "" : " err"}`;
      const t = document.createElement("span");
      t.textContent = fmtTime(ev.timestampMs);
      const cat = document.createElement("span");
      cat.className = "log-cat";
      cat.textContent = STAGE_LABELS[ev.category] ?? ev.category;
      const body = document.createElement("div");
      const lbl = document.createElement("div");
      lbl.textContent = ev.label;
      body.appendChild(lbl);
      if (ev.detail) {
        const det = document.createElement("div");
        det.className = "log-detail";
        det.textContent = ev.detail;
        body.appendChild(det);
      }
      const dur = document.createElement("span");
      dur.className = "num";
      dur.textContent = fmtMs(ev.durationMs);
      row.append(t, cat, body, dur);
      return row;
    }),
  );
}

async function refreshToolsPanel(): Promise<void> {
  const [servers, skills, memories] = await Promise.all([
    bridge.listMcpServers().catch(() => []),
    bridge.listSkills().catch(() => []),
    bridge.listMemories().catch(() => []),
  ]);

  if (servers.length === 0) {
    const empty = document.createElement("small");
    empty.className = "mono";
    empty.textContent = "No MCP servers connected (~/.config/gemdive/mcp.json).";
    mcpList.replaceChildren(empty);
  } else {
    mcpList.replaceChildren(
      ...servers.map((srv) => {
        const row = document.createElement("div");
        row.className = "row";
        row.style.padding = "6px 0";
        const copy = document.createElement("div");
        copy.className = "copy";
        const title = document.createElement("strong");
        title.textContent = `${srv.name} (${srv.transport} · ${srv.toolCount} tools)`;
        const sub = document.createElement("small");
        sub.className = "mono";
        sub.textContent = srv.tools.join(", ") || "no tools";
        copy.append(title, sub);
        row.append(copy);
        return row;
      }),
    );
  }

  if (skills.length === 0) {
    const empty = document.createElement("small");
    empty.className = "mono";
    empty.textContent = "No saved skills yet — ask Gem to save any multi-step workflow.";
    skillsList.replaceChildren(empty);
  } else {
    skillsList.replaceChildren(
      ...skills.map((sk) => {
        const row = document.createElement("div");
        row.className = "row";
        row.style.padding = "6px 0";
        const copy = document.createElement("div");
        copy.className = "copy";
        const title = document.createElement("strong");
        title.textContent = `${sk.name} (${sk.steps.length} steps)`;
        const sub = document.createElement("small");
        sub.textContent = sk.params.length
          ? `${sk.description} · params: ${sk.params.join(", ")}`
          : sk.description;
        copy.append(title, sub);
        const del = document.createElement("button");
        del.className = "btn-sm";
        del.type = "button";
        del.textContent = "Delete";
        del.addEventListener("click", async () => {
          await bridge.deleteSkill(sk.name);
          void refreshToolsPanel();
        });
        row.append(copy, del);
        return row;
      }),
    );
  }

  if (memories.length === 0) {
    const empty = document.createElement("small");
    empty.className = "mono";
    empty.textContent = "No saved memories yet.";
    memoriesList.replaceChildren(empty);
  } else {
    memoriesList.replaceChildren(
      ...memories.map((m) => {
        const row = document.createElement("div");
        row.className = "row";
        row.style.padding = "6px 0";
        const copy = document.createElement("div");
        copy.className = "copy";
        const title = document.createElement("strong");
        title.textContent = m.key;
        const sub = document.createElement("small");
        sub.textContent = m.value;
        copy.append(title, sub);
        const del = document.createElement("button");
        del.className = "btn-sm";
        del.type = "button";
        del.textContent = "Delete";
        del.addEventListener("click", async () => {
          await bridge.deleteMemory(m.key);
          void refreshToolsPanel();
        });
        row.append(copy, del);
        return row;
      }),
    );
  }
}

reloadMcpBtn.addEventListener("click", async () => {
  reloadMcpBtn.disabled = true;
  reloadMcpBtn.textContent = "Reloading…";
  try {
    await bridge.reloadMcpServers();
    await refreshToolsPanel();
  } finally {
    reloadMcpBtn.disabled = false;
    reloadMcpBtn.textContent = "Reload MCP";
  }
});

refreshToolsBtn.addEventListener("click", () => {
  void refreshToolsPanel();
});

function renderDiagnostics(status: DiagnosticsStatus): void {
  persistTelemetryToggle.checked = status.persistTelemetry;
  const ipsCount = status.recentIpsReports.length;
  const hasCrashLog = Boolean(status.crashLogTail);
  if (status.previousCrashDetected || ipsCount > 0 || hasCrashLog) {
    crashBanner.hidden = false;
    if (status.previousCrashDetected && status.previousSession) {
      crashBannerTitle.textContent = "Previous session ended unexpectedly";
      crashBannerMeta.textContent = `v${status.previousSession.version} · pid ${status.previousSession.pid}`;
    } else if (ipsCount > 0) {
      crashBannerTitle.textContent = `${ipsCount} macOS crash report${ipsCount === 1 ? "" : "s"} found`;
      crashBannerMeta.textContent = status.recentIpsReports[0].fileName;
    } else {
      crashBannerTitle.textContent = "Rust panic log recorded";
      crashBannerMeta.textContent = "crash.log";
    }
    const latestIps = status.recentIpsReports[0];
    if (latestIps) {
      const exc = [latestIps.exceptionType, latestIps.signal].filter(Boolean).join(" / ");
      const term = latestIps.terminationReason ? ` · ${latestIps.terminationReason}` : "";
      crashBannerDetail.textContent = `${latestIps.fileName}${exc ? ` · ${exc}` : ""}${term}`;
    } else if (status.crashLogTail) {
      const firstLine = status.crashLogTail.split("\n").find((l) => l.includes("PANIC")) ?? status.crashLogTail.slice(0, 140);
      crashBannerDetail.textContent = firstLine;
    } else {
      crashBannerDetail.textContent = "Export diagnostics to inspect the pre-crash flight recorder.";
    }
  } else {
    crashBanner.hidden = true;
  }
  const bits = [
    status.persistTelemetry ? "Disk flight recorder active" : "Disk saving paused",
    ipsCount > 0 ? `${ipsCount} .ips report${ipsCount === 1 ? "" : "s"}` : "0 .ips reports",
    hasCrashLog ? "crash.log present" : "no crash.log",
  ];
  diagStatusText.textContent = bits.join(" · ");
}

async function refreshTelemetry(): Promise<void> {
  const [snap, usage, diag] = await Promise.all([
    bridge.getTelemetry(),
    bridge.getUsageTotals().catch(() => null),
    bridge.getDiagnosticsStatus().catch(() => null),
  ]);
  renderTelemetry(snap);
  if (usage) {
    telUsage.textContent = `${usage.duplexSeconds}s Duplex · ${usage.inputTokens} in / ${usage.outputTokens} out`;
  }
  if (diag) {
    renderDiagnostics(diag);
  }
}

tabButtons.forEach((btn) =>
  btn.addEventListener("click", () => selectTab(btn.dataset.tab ?? "general")),
);

hotkeyButtons.forEach((btn) =>
  btn.addEventListener("click", () =>
    void persist({ hotkeyMode: btn.dataset.hotkey as HotkeyMode }),
  ),
);

shortcutSelect.addEventListener("change", async () => {
  await persist({ hotkeyShortcut: shortcutSelect.value });
  void refreshHotkeyStatus();
});

async function refreshHotkeyStatus(): Promise<void> {
  try {
    const status = await bridge.getHotkeyStatus();
    hotkeyStatus.textContent = status;
    hotkeyStatus.style.color = status.startsWith("Active") ? "#2EE59D" : "#FFB3BA";
  } catch {
    hotkeyStatus.textContent = "Unavailable";
  }
}

testSpeakerBtn.addEventListener("click", async () => {
  testSpeakerBtn.disabled = true;
  audioTestStatus.textContent = "Playing chime…";
  try {
    const desc = await bridge.testAudioOutput();
    audioTestStatus.textContent = `✓ ${desc}`;
  } catch (err) {
    audioTestStatus.textContent = String(err);
  } finally {
    testSpeakerBtn.disabled = false;
  }
});

autoHideToggle.addEventListener("change", () =>
  void persist({ autoHideDock: autoHideToggle.checked }),
);

allowScreenshotsToggle.addEventListener("change", () =>
  void persist({ allowScreenshots: allowScreenshotsToggle.checked }),
);

persistTelemetryToggle.addEventListener("change", async () => {
  await persist({ persistTelemetry: persistTelemetryToggle.checked });
  void refreshTelemetry();
});

exportDiagBtn.addEventListener("click", async () => {
  exportDiagBtn.disabled = true;
  exportDiagBtn.textContent = "Saving…";
  try {
    const res = await bridge.exportDiagnosticsBundle();
    diagStatusText.textContent = `Saved (${res.eventCount} events, ${res.ipsReportsFound} .ips) → ${res.path}`;
    exportDiagBtn.textContent = "Saved ✓";
  } catch (err) {
    diagStatusText.textContent = `Export failed: ${String(err)}`;
    exportDiagBtn.textContent = "Save failed";
  } finally {
    window.setTimeout(() => {
      exportDiagBtn.disabled = false;
      exportDiagBtn.textContent = "Save Diagnostics…";
    }, 1800);
  }
});

revealLogsBtn.addEventListener("click", async () => {
  try {
    await bridge.revealDiagnosticsFolder();
  } catch (err) {
    diagStatusText.textContent = String(err);
  }
});

delayButtons.forEach((btn) =>
  btn.addEventListener("click", () =>
    void persist({ autoHideDelayMs: Number(btn.dataset.delay) }),
  ),
);

voiceEnabledToggle.addEventListener("change", () =>
  void persist({ voiceEnabled: voiceEnabledToggle.checked }),
);

voiceVolume.addEventListener("input", () => {
  const pct = Number(voiceVolume.value);
  voiceVolumeVal.textContent = `${pct}%`;
  void persist({ voiceVolume: pct / 100 });
});

greetToggle.addEventListener("change", () =>
  void persist({ greetOnConnect: greetToggle.checked }),
);

voiceSelect.addEventListener("change", () =>
  void persist({ voiceName: voiceSelect.value }),
);

langSelect.addEventListener("change", () =>
  void persist({ voiceLanguage: langSelect.value }),
);

modelButtons.forEach((btn) =>
  btn.addEventListener("click", () =>
    void persist({ defaultModel: btn.dataset.model as LiveModelId }),
  ),
);

thinkingButtons.forEach((btn) =>
  btn.addEventListener("click", () =>
    void persist({
      thinkingLevel: btn.dataset.thinking as "minimal" | "low" | "medium" | "high",
    }),
  ),
);

localPlanner.addEventListener("change", () => {
  void persist({ localPlanner: localPlanner.value.trim() });
});

let promptTimer: number | null = null;
promptExtra.addEventListener("input", () => {
  if (promptTimer !== null) window.clearTimeout(promptTimer);
  promptTimer = window.setTimeout(() => {
    void persist({ systemPromptExtra: promptExtra.value });
  }, 400);
});

document.getElementById("openSetupBtn")?.addEventListener("click", () => {
  void bridge.openOnboarding();
});

document.getElementById("clearTelBtn")?.addEventListener("click", () => {
  void bridge.clearTelemetry();
});

document.getElementById("copyTelBtn")?.addEventListener("click", async () => {
  const btn = document.getElementById("copyTelBtn") as HTMLButtonElement;
  try {
    await navigator.clipboard.writeText(JSON.stringify(latestTel, null, 2));
    btn.textContent = "Copied ✓";
  } catch {
    btn.textContent = "Copy failed";
  }
  window.setTimeout(() => {
    btn.textContent = "Copy JSON";
  }, 1500);
});

function renderReleaseNotes(markdown: string): void {
  const nodes: HTMLElement[] = [];
  let list: HTMLUListElement | null = null;
  const flushList = () => {
    if (list) {
      nodes.push(list);
      list = null;
    }
  };
  for (const rawLine of markdown.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) {
      flushList();
      continue;
    }
    if (line.startsWith("### ") || line.startsWith("## ")) {
      flushList();
      const h = document.createElement("h4");
      h.textContent = line.replace(/^#{2,3}\s+/, "");
      nodes.push(h);
    } else if (line.startsWith("- ") || line.startsWith("* ")) {
      if (!list) list = document.createElement("ul");
      const li = document.createElement("li");
      li.textContent = line.slice(2).replace(/\*\*/g, "").replace(/`/g, "");
      list.appendChild(li);
    } else {
      flushList();
      const p = document.createElement("p");
      p.textContent = line.replace(/\*\*/g, "").replace(/`/g, "");
      nodes.push(p);
    }
  }
  flushList();
  releaseNotes.replaceChildren(...nodes);
}

let installedVersion = "0.1.2";

function renderUpdate(info: UpdateInfo | null): void {
  if (!info) {
    updateBox.hidden = true;
    return;
  }
  updateStatus.textContent = `Update available: v${info.version} (installed v${info.currentVersion})`;
  updateTitle.textContent = `GemDive v${info.version}`;
  updateDate.textContent = info.date ? info.date.slice(0, 10) : "";
  renderReleaseNotes(info.notes);
  updateBox.hidden = false;
}

checkUpdateBtn.addEventListener("click", async () => {
  checkUpdateBtn.disabled = true;
  checkUpdateBtn.textContent = "Checking…";
  updateStatus.textContent = "Checking GitHub Releases…";
  try {
    const info = await bridge.checkForUpdate();
    if (info) {
      renderUpdate(info);
    } else {
      updateBox.hidden = true;
      updateStatus.textContent = `Up to date (v${installedVersion})`;
    }
  } catch (err) {
    updateStatus.textContent = `Update check failed: ${String(err)}`;
  } finally {
    checkUpdateBtn.disabled = false;
    checkUpdateBtn.textContent = "Check for updates";
  }
});

installUpdateBtn.addEventListener("click", async () => {
  installUpdateBtn.disabled = true;
  checkUpdateBtn.disabled = true;
  installUpdateBtn.textContent = "Downloading…";
  updateProgressWrap.hidden = false;
  updateProgressBar.style.width = "8%";
  updateMeta.textContent = "Starting download…";
  try {
    await bridge.installUpdate();
  } catch (err) {
    installUpdateBtn.disabled = false;
    checkUpdateBtn.disabled = false;
    installUpdateBtn.textContent = "Download & restart";
    updateMeta.textContent = String(err);
  }
});

void listen<UpdateInfo>("gemdive://update-available", (ev) => renderUpdate(ev.payload));
void listen<UpdateProgress>("gemdive://update-progress", (ev) => {
  const { downloaded, total, done } = ev.payload;
  if (done) {
    updateProgressBar.style.width = "100%";
    updateMeta.textContent = "Installing and restarting…";
    return;
  }
  if (total && total > 0) {
    const pct = Math.min(100, Math.round((downloaded / total) * 100));
    updateProgressBar.style.width = `${pct}%`;
    updateMeta.textContent = `${pct}% (${(downloaded / 1048576).toFixed(1)} / ${(total / 1048576).toFixed(1)} MB)`;
  } else {
    updateMeta.textContent = `${(downloaded / 1048576).toFixed(1)} MB downloaded…`;
  }
});

void listen<string>("gemdive://settings-tab", (ev) => selectTab(ev.payload));
void listen<AppSettings>("gemdive://settings", (ev) => renderSettings(ev.payload));
void listen<TelemetrySnapshot>("gemdive://telemetry", (ev) => renderTelemetry(ev.payload));

void bridge.getAppVersion().then((v) => {
  installedVersion = v;
  settingsVersion.textContent = `v${v}`;
  updateStatus.textContent = `Installed: v${v}`;
}).catch(() => {});
void bridge.getPendingUpdate().then(renderUpdate).catch(() => {});
void bridge.getSettings().then(renderSettings);
void refreshHotkeyStatus();
void refreshTelemetry();
