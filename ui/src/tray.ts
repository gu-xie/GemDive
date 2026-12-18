import "./tray.css";
import brandInk from "@brand/svg/gemdive-ink.svg";
import brandWhite from "@brand/svg/gemdive-white.svg";
import { listen } from "@tauri-apps/api/event";
import { bridge, subscribeSnapshot } from "./bridge";
import type { AppSettings, Mode, OverlayVisualState, TaskSnapshot, UpdateInfo } from "./types";

const brandLogo = document.getElementById("brandLogo") as HTMLImageElement;
const darkScheme = window.matchMedia("(prefers-color-scheme: dark)");
const syncBrandLogo = () => {
  brandLogo.src = darkScheme.matches ? brandWhite : brandInk;
};
syncBrandLogo();
darkScheme.addEventListener("change", syncBrandLogo);

const popoverEl = document.getElementById("popover")!;
const enginesEl = document.getElementById("engines")!;
const permsSummary = document.getElementById("permsSummary")!;
const permsList = document.getElementById("permsList")!;
const permAx = document.getElementById("permAx") as HTMLButtonElement;
const permScreen = document.getElementById("permScreen") as HTMLButtonElement;
const permMic = document.getElementById("permMic") as HTMLButtonElement;
const liveDot = document.getElementById("liveDot")!;
const liveLabel = document.getElementById("liveLabel")!;
const liveToggleBtn = document.getElementById("liveToggleBtn") as HTMLButtonElement;
const hydrogenForm = document.getElementById("hydrogenForm") as HTMLFormElement;
const hydrogenGoal = document.getElementById("hydrogenGoal") as HTMLInputElement;
const hotkeyHint = document.getElementById("hotkeyHint")!;
const trayVersion = document.getElementById("trayVersion")!;
const updateBanner = document.getElementById("updateBanner") as HTMLButtonElement;
const toolStatus = document.getElementById("toolStatus")!;
const usageText = document.getElementById("usageText")!;
const clearMemBtn = document.getElementById("clearMemBtn") as HTMLButtonElement;
const devPanel = document.getElementById("devPanel")!;
const devStatus = document.getElementById("devStatus")!;
const modeButtons = Array.from(
  document.querySelectorAll<HTMLButtonElement>(".seg [data-mode]"),
);

let isConnected = false;
let confirmClearTimer: number | null = null;

function setToolStatus(text: string, isError = false): void {
  toolStatus.textContent = text;
  toolStatus.title = text;
  toolStatus.classList.toggle("err", isError);
}

async function refreshUsage(): Promise<void> {
  try {
    const u = await bridge.getUsageTotals();
    usageText.textContent = `${u.duplexSeconds}s · ${u.inputTokens} in / ${u.outputTokens} out`;
  } catch {
    usageText.textContent = "Usage unavailable";
  }
}

let lastTrayHeight = 0;
function syncTrayHeight(): void {
  const h = Math.ceil(popoverEl.getBoundingClientRect().height);
  if (h > 0 && h !== lastTrayHeight) {
    lastTrayHeight = h;
    void bridge.setTrayHeight(h);
  }
}

new ResizeObserver(syncTrayHeight).observe(popoverEl);

function render(snap: TaskSnapshot): void {
  isConnected = snap.liveConnected;
  for (const btn of modeButtons) {
    btn.setAttribute("aria-pressed", String(btn.dataset.mode === snap.mode));
  }

  liveDot.className = `status-dot${
    snap.liveConnected
      ? " connected"
      : snap.liveConnecting
        ? " connecting"
        : snap.liveError
          ? " error"
          : ""
  }`;
  liveLabel.textContent = snap.liveConnected
    ? `Connected · ${
        snap.liveModel === "gemini-live-1"
          ? "Live 1"
          : snap.liveModel === "gemini-decision-2"
            ? "Decision 2"
            : "Duplex 1"
      }`
    : snap.liveConnecting
      ? "Connecting…"
      : !snap.apiKeyConfigured
        ? "No API key"
        : snap.liveError
          ? "Connection error"
          : "Offline";
  liveLabel.classList.toggle("muted", !snap.liveConnected);
  liveToggleBtn.disabled = snap.liveConnecting;
  liveToggleBtn.textContent = snap.liveConnected
    ? "Disconnect"
    : snap.liveConnecting
      ? "Connecting…"
      : "Connect";
  liveToggleBtn.classList.toggle("connected", snap.liveConnected);

  enginesEl.replaceChildren(
    ...snap.engines.map((eng) => {
      const row = document.createElement("div");
      row.className = "engine-row";
      const name = document.createElement("span");
      name.textContent = eng.name;
      const status = document.createElement("span");
      status.className = "engine-status mono";
      const dot = document.createElement("i");
      dot.className = `dot ${eng.status}`;
      status.append(dot, document.createTextNode(eng.detail));
      row.append(name, status);
      return row;
    }),
  );

  const allGranted =
    snap.permissions.accessibility &&
    snap.permissions.screenRecording &&
    snap.permissions.microphone;
  permsSummary.hidden = !allGranted;
  permsList.hidden = allGranted;
  permAx.textContent = snap.permissions.accessibility ? "Granted" : "Grant";
  permAx.classList.toggle("ok", snap.permissions.accessibility);
  permScreen.textContent = snap.permissions.screenRecording ? "Granted" : "Grant";
  permScreen.classList.toggle("ok", snap.permissions.screenRecording);
  permMic.textContent = snap.permissions.microphone ? "Granted" : "Grant";
  permMic.classList.toggle("ok", snap.permissions.microphone);
  if (snap.liveError && !snap.liveConnected && !toolStatus.textContent) {
    setToolStatus(snap.liveError, true);
  }

  devPanel.hidden = !snap.devMode;
  window.requestAnimationFrame(syncTrayHeight);
}

for (const btn of modeButtons) {
  btn.addEventListener("click", () => {
    void bridge.setMode(btn.dataset.mode as Mode);
  });
}

liveToggleBtn.addEventListener("click", async () => {
  if (isConnected) {
    await bridge.disconnectLive();
    setToolStatus("Disconnected");
  } else {
    setToolStatus("Connecting to Gemini Live…");
    try {
      const id = await bridge.connectLive();
      setToolStatus(`Connected (${id.slice(0, 12)})`);
    } catch (err) {
      setToolStatus(String(err), true);
    }
  }
});

hydrogenForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  const goal = hydrogenGoal.value.trim();
  if (!goal) return;
  setToolStatus("Planning with Hydrogen…");
  try {
    const count = await bridge.escalateHydrogen(goal);
    hydrogenGoal.value = "";
    setToolStatus(`${count.acknowledged} of ${count.submitted} acknowledged · ${count.failed} failed`, count.failed > 0);
  } catch (err) {
    setToolStatus(String(err), true);
  }
});

clearMemBtn.addEventListener("click", async () => {
  if (confirmClearTimer === null) {
    clearMemBtn.textContent = "Confirm?";
    confirmClearTimer = window.setTimeout(() => {
      confirmClearTimer = null;
      clearMemBtn.textContent = "Clear";
    }, 3000);
    return;
  }
  window.clearTimeout(confirmClearTimer);
  confirmClearTimer = null;
  clearMemBtn.textContent = "Clear";
  try {
    await bridge.clearMemory();
    await refreshUsage();
    setToolStatus("History cleared");
  } catch (err) {
    setToolStatus(String(err));
  }
});

permMic.addEventListener("click", async () => {
  const ok = await bridge.requestMicrophone();
  await bridge.refreshPermissions();
  if (!ok) {
    void bridge.openPrivacySettings("microphone");
  }
});

window.addEventListener("focus", () => {
  void refreshUsage();
  void bridge.refreshPermissions();
  lastTrayHeight = 0;
  window.requestAnimationFrame(syncTrayHeight);
});

permAx.addEventListener("click", async () => {
  await bridge.requestAccessibility();
  await bridge.refreshPermissions();
});

permScreen.addEventListener("click", async () => {
  await bridge.requestScreenRecording();
  await bridge.refreshPermissions();
});

document.getElementById("devStates")?.addEventListener("click", (e) => {
  const btn = (e.target as HTMLElement).closest<HTMLButtonElement>("[data-st]");
  if (!btn) return;
  const st = btn.dataset.st as OverlayVisualState;
  devStatus.textContent = `Overlay → ${st}`;
  void bridge.devSetOverlayState(st);
});

document.getElementById("devNudge")?.addEventListener("click", async () => {
  devStatus.textContent = "Running CGEvent nudge…";
  try {
    devStatus.textContent = await bridge.devInputProofOfLife();
  } catch (err) {
    devStatus.textContent = String(err);
  }
});

document.getElementById("devConsentPay")?.addEventListener("click", async () => {
  try {
    await bridge.devTriggerConsentDemo("pay");
    devStatus.textContent = "Opened consent sheet";
  } catch (err) {
    devStatus.textContent = String(err);
  }
});

document.getElementById("openSettings")?.addEventListener("click", () => {
  void bridge.openSettings("general");
});

document.getElementById("openOnboard")?.addEventListener("click", () => {
  void bridge.openOnboarding();
});

document.getElementById("quitBtn")?.addEventListener("click", () => {
  void bridge.quitApp();
});

function formatShortcut(sc?: string): string {
  switch (sc) {
    case "Alt+Space":
      return "⌥ Space";
    case "Alt+KeyG":
      return "⌥ G";
    case "Super+Shift+KeyG":
      return "⌘ ⇧ G";
    default:
      return "⌃ Space";
  }
}

function applyHotkeyHint(s: AppSettings): void {
  const key = formatShortcut(s.hotkeyShortcut);
  hotkeyHint.textContent = `${key} ${s.hotkeyMode === "push" ? "push to talk" : s.hotkeyMode}`;
}

function showUpdateBanner(info: UpdateInfo | null): void {
  if (!info) {
    updateBanner.hidden = true;
    return;
  }
  updateBanner.textContent = `↑ Update to v${info.version} · Release notes`;
  updateBanner.hidden = false;
}

updateBanner.addEventListener("click", () => {
  void bridge.openSettings("general");
});

void bridge.getAppVersion().then((v) => {
  trayVersion.textContent = `v${v}`;
}).catch(() => {});
void bridge.getPendingUpdate().then(showUpdateBanner).catch(() => {});
void listen<UpdateInfo>("gemdive://update-available", (ev) => showUpdateBanner(ev.payload));
void bridge.getSettings().then(applyHotkeyHint).catch(() => {});
void listen<AppSettings>("gemdive://settings", (ev) => applyHotkeyHint(ev.payload));
void refreshUsage();
void subscribeSnapshot(render);
