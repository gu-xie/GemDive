import "./dock.css";
import { bridge, subscribeSnapshot } from "./bridge";
import type { Mode, TaskSnapshot } from "./types";

const wave = document.getElementById("wave")!;
const modeTitle = document.getElementById("modeTitle")!;
const modeSub = document.getElementById("modeSub")!;
const pauseBtn = document.getElementById("pauseBtn") as HTMLButtonElement;
const actionBtn = document.getElementById("actionBtn") as HTMLButtonElement;
const typeToggle = document.getElementById("typeToggle") as HTMLButtonElement;
const settingsBtn = document.getElementById("settingsBtn") as HTMLButtonElement;
const typedBar = document.getElementById("typedBar") as HTMLFormElement;
const typedInput = document.getElementById("typedInput") as HTMLInputElement;
const typedClose = document.getElementById("typedClose") as HTMLButtonElement;
const briefCard = document.getElementById("briefCard")!;
const briefTag = document.getElementById("briefTag")!;
const briefGoal = document.getElementById("briefGoal")!;
const briefApps = document.getElementById("briefApps")!;
const briefProhibited = document.getElementById("briefProhibited")!;
const briefCheck = document.getElementById("briefCheck")!;
const briefCancelBtn = document.getElementById("briefCancelBtn") as HTMLButtonElement;
const briefApproveBtn = document.getElementById("briefApproveBtn") as HTMLButtonElement;
const modeButtons = Array.from(
  document.querySelectorAll<HTMLButtonElement>("[data-mode]"),
);

let latest: TaskSnapshot | null = null;
let expanded = false;
let lastRequestedHeight = 86;

function syncDockHeight(showBrief: boolean): void {
  let target = 86;
  if (expanded) target += 48;
  if (showBrief) target += 156;
  if (target !== lastRequestedHeight) {
    lastRequestedHeight = target;
    void bridge.setDockHeight(target);
  }
}

async function setExpanded(next: boolean): Promise<void> {
  expanded = next;
  typedBar.hidden = !next;
  typeToggle.setAttribute("aria-pressed", String(next));
  void bridge.setDockPinned(next);
  const showBrief = Boolean(latest && !latest.standby && latest.phase === "ready" && latest.activeBrief);
  syncDockHeight(showBrief);
  if (next) {
    typedInput.focus();
  }
}

function render(snap: TaskSnapshot): void {
  latest = snap;
  const isPaused = snap.phase === "paused";
  const isStopped = snap.phase === "stopped";
  const isReady = !snap.standby && snap.phase === "ready" && Boolean(snap.activeBrief);
  const isRunning = !snap.standby && snap.phase === "running";
  const missingKey = !snap.standby && !snap.apiKeyConfigured;

  if (missingKey) {
    modeTitle.textContent = "Offline · No API key";
    modeSub.textContent = "Open Setup to connect your Gemini API key";
  } else if (snap.liveConnecting) {
    modeTitle.textContent = `${snap.statusTitle} · Connecting…`;
    modeSub.textContent = "Opening Gemini Live session…";
  } else {
    modeTitle.textContent =
      snap.liveConnected && !snap.standby ? `${snap.statusTitle} · Live` : snap.statusTitle;
    if (isReady && snap.activeBrief) {
      modeSub.textContent = `Review scope above — ${snap.activeBrief.goal}`;
    } else if (snap.transcript && !snap.standby) {
      modeSub.textContent = snap.transcript;
    } else if (snap.liveError && !snap.liveConnected) {
      modeSub.textContent = snap.liveError;
    } else {
      modeSub.textContent = snap.statusSubtitle;
    }
  }
  modeSub.title = modeSub.textContent ?? "";

  const isLiveWave = snap.liveConnected && !snap.standby && !isPaused && !isStopped;
  wave.className = `wave ${
    isPaused
      ? "paused"
      : isLiveWave
        ? "live"
        : snap.liveConnecting
          ? "connecting"
          : "idle"
  }`;
  modeTitle.classList.toggle("paused", isPaused);

  if (isReady && snap.activeBrief) {
    briefCard.hidden = false;
    briefTag.textContent = `Review plan · rev ${snap.activeBrief.revision}`;
    briefGoal.textContent = snap.activeBrief.goal;
    briefApps.textContent = snap.activeBrief.allowedApps.length
      ? snap.activeBrief.allowedApps.join(", ")
      : "Any active app";
    briefProhibited.textContent = snap.activeBrief.prohibited.length
      ? snap.activeBrief.prohibited.join(", ")
      : "None specified";
    briefCheck.textContent = snap.activeBrief.successCheck || "Visible confirmation";
  } else {
    briefCard.hidden = true;
  }
  syncDockHeight(isReady);

  for (const btn of modeButtons) {
    btn.setAttribute("aria-pressed", String(!snap.standby && btn.dataset.mode === snap.mode));
  }

  if (isRunning) {
    pauseBtn.hidden = false;
    pauseBtn.textContent = "Pause";
  } else if (isPaused) {
    pauseBtn.hidden = false;
    pauseBtn.textContent = "Stop";
  } else {
    pauseBtn.hidden = true;
  }

  if (missingKey) {
    actionBtn.textContent = "Open Setup";
    actionBtn.className = "dock-action muted";
  } else if (snap.standby || isStopped) {
    actionBtn.textContent = "Ask";
    actionBtn.className = "dock-action muted";
  } else if (isReady) {
    actionBtn.textContent = "Approve & run";
    actionBtn.className = "dock-action approve";
  } else if (isPaused) {
    actionBtn.textContent = "Resume";
    actionBtn.className = "dock-action resume";
  } else {
    actionBtn.textContent = "■ Stop · Esc";
    actionBtn.className = "dock-action";
  }
}

for (const btn of modeButtons) {
  btn.addEventListener("click", () => {
    void bridge.setMode(btn.dataset.mode as Mode);
  });
}

pauseBtn.addEventListener("click", () => {
  if (latest?.phase === "paused") {
    void bridge.stopRun();
  } else {
    void bridge.pauseRun();
  }
});

settingsBtn.addEventListener("click", () => {
  void bridge.openSettings();
});

actionBtn.addEventListener("click", () => {
  if (!latest) return;
  if (!latest.standby && !latest.apiKeyConfigured) {
    void bridge.openOnboarding();
  } else if (latest.standby || latest.phase === "stopped") {
    void bridge.toggleStandby();
  } else if (latest.phase === "ready" && latest.activeBrief) {
    void bridge.approveBrief(latest.activeBrief.revision);
  } else if (latest.phase === "paused") {
    void bridge.resumeRun();
  } else {
    void bridge.stopRun();
  }
});

briefCancelBtn.addEventListener("click", () => {
  void bridge.stopRun();
});

briefApproveBtn.addEventListener("click", () => {
  if (latest?.activeBrief) {
    void bridge.approveBrief(latest.activeBrief.revision);
  }
});

typeToggle.addEventListener("click", () => {
  void setExpanded(!expanded);
});

typedClose.addEventListener("click", () => {
  void setExpanded(false);
});

typedBar.addEventListener("submit", async (e) => {
  e.preventDefault();
  const text = typedInput.value.trim();
  if (!text) return;
  try {
    const handledLocally = await bridge.runLocalCommand(text);
    if (!handledLocally) {
      await bridge.sendTypedTurn(text);
    }
    typedInput.value = "";
    void setExpanded(false);
    if (latest?.phase === "paused") {
      void bridge.resumeRun();
    }
  } catch (err) {
    modeSub.textContent = String(err);
    modeSub.title = modeSub.textContent;
  }
});

window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    e.preventDefault();
    if (expanded) {
      void setExpanded(false);
    } else if (latest?.standby) {
      void bridge.dismissDock();
    } else {
      void bridge.stopRun();
    }
  } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
    e.preventDefault();
    void setExpanded(!expanded);
  } else if ((e.metaKey || e.ctrlKey) && e.key === ",") {
    e.preventDefault();
    void bridge.openSettings();
  }
});

document.body.addEventListener("mouseenter", () => {
  void bridge.setDockPinned(true);
});
document.body.addEventListener("mouseleave", () => {
  if (!expanded) {
    void bridge.setDockPinned(false);
  }
});

void subscribeSnapshot(render);
