import "./tray.css";
import brandWhite from "@brand/svg/gemdive-white.svg";
import { bridge, subscribeSnapshot } from "./bridge";
import type { Mode, OverlayVisualState, TaskSnapshot } from "./types";

const brandLogo = document.getElementById("brandLogo") as HTMLImageElement;
brandLogo.src = brandWhite;

const enginesEl = document.getElementById("engines")!;
const permAx = document.getElementById("permAx") as HTMLButtonElement;
const permScreen = document.getElementById("permScreen") as HTMLButtonElement;
const permMic = document.getElementById("permMic") as HTMLButtonElement;
const liveLabel = document.getElementById("liveLabel")!;
const liveToggleBtn = document.getElementById("liveToggleBtn") as HTMLButtonElement;
const hydrogenForm = document.getElementById("hydrogenForm") as HTMLFormElement;
const hydrogenGoal = document.getElementById("hydrogenGoal") as HTMLInputElement;
const acpForm = document.getElementById("acpForm") as HTMLFormElement;
const acpWorkspace = document.getElementById("acpWorkspace") as HTMLInputElement;
const acpCancelBtn = document.getElementById("acpCancelBtn") as HTMLButtonElement;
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

function render(snap: TaskSnapshot): void {
  isConnected = snap.liveConnected;
  for (const btn of modeButtons) {
    btn.setAttribute("aria-pressed", String(!snap.standby && btn.dataset.mode === snap.mode));
  }

  liveLabel.textContent = snap.liveConnected
    ? `Live · ${snap.liveModel === "gemini-live-1" ? "Live 1" : "Duplex 1"}`
    : snap.liveConnecting
      ? "Live · Connecting…"
      : !snap.apiKeyConfigured
        ? "Live · No API key"
        : snap.liveError
          ? "Live · Error"
          : "Live · Offline";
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

  permAx.textContent = snap.permissions.accessibility ? "Granted" : "Grant";
  permAx.classList.toggle("ok", snap.permissions.accessibility);
  permScreen.textContent = snap.permissions.screenRecording ? "Granted" : "Grant";
  permScreen.classList.toggle("ok", snap.permissions.screenRecording);
  permMic.textContent = snap.permissions.microphone ? "Granted" : "Grant";
  permMic.classList.toggle("ok", snap.permissions.microphone);
  acpCancelBtn.hidden = !snap.acpRunning;
  if (snap.acpStatusText && snap.acpRunning) {
    setToolStatus(`ACP: ${snap.acpStatusText}`);
  } else if (snap.liveError && !snap.liveConnected && !toolStatus.textContent) {
    setToolStatus(snap.liveError, true);
  }

  devPanel.hidden = !snap.devMode;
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
    setToolStatus("Connecting to Duplex 1…");
    try {
      const id = await bridge.connectLive("duplex-1");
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
    setToolStatus(`Queued ${count} Hydrogen step(s)`);
  } catch (err) {
    setToolStatus(String(err), true);
  }
});

acpForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  const ws = acpWorkspace.value.trim();
  if (!ws) return;
  setToolStatus("Starting agy acp…");
  try {
    await bridge.delegateCodingTask(ws, "Inspect workspace and await instructions.");
    acpWorkspace.value = "";
    setToolStatus("ACP session started");
  } catch (err) {
    setToolStatus(String(err), true);
  }
});

acpCancelBtn.addEventListener("click", async () => {
  await bridge.cancelCodingTask();
  setToolStatus("ACP: Cancellation pending…");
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

document.getElementById("openOnboard")?.addEventListener("click", () => {
  void bridge.openOnboarding();
});

document.getElementById("quitBtn")?.addEventListener("click", () => {
  void bridge.quitApp();
});

void refreshUsage();
void subscribeSnapshot(render);
