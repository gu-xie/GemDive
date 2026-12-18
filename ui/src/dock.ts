import "./dock.css";
import { bridge, subscribeSnapshot } from "./bridge";
import type { Mode, TaskSnapshot } from "./types";

const wave = document.getElementById("wave")!;
const modeTitle = document.getElementById("modeTitle")!;
const modeSub = document.getElementById("modeSub")!;
const actionBtn = document.getElementById("actionBtn") as HTMLButtonElement;
const typeToggle = document.getElementById("typeToggle") as HTMLButtonElement;
const typedBar = document.getElementById("typedBar") as HTMLFormElement;
const typedInput = document.getElementById("typedInput") as HTMLInputElement;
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
  const showBrief = Boolean(latest && !latest.standby && latest.phase === "ready" && latest.activeBrief);
  syncDockHeight(showBrief);
  if (next) {
    typedInput.focus();
  }
}

function render(snap: TaskSnapshot): void {
  latest = snap;
  modeTitle.textContent = snap.liveConnected && !snap.standby
    ? `${snap.statusTitle} · Live`
    : snap.statusTitle;

  if (snap.phase === "ready" && snap.activeBrief) {
    modeSub.textContent = `Plan: ${snap.activeBrief.goal}`;
  } else if (snap.transcript && !snap.standby) {
    modeSub.textContent = snap.transcript;
  } else if (snap.liveError && !snap.liveConnected) {
    modeSub.textContent = snap.liveError;
  } else {
    modeSub.textContent = snap.statusSubtitle;
  }

  const isPaused = snap.phase === "paused";
  const isReady = !snap.standby && snap.phase === "ready" && Boolean(snap.activeBrief);
  const isLive = !snap.standby && !isPaused && snap.phase !== "stopped";
  wave.className = `wave ${isPaused ? "paused" : isLive ? "live" : "idle"}`;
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

  if (snap.standby) {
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

actionBtn.addEventListener("click", () => {
  if (!latest) return;
  if (latest.standby) {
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

typedBar.addEventListener("submit", async (e) => {
  e.preventDefault();
  const text = typedInput.value.trim();
  if (!text) return;
  typedInput.value = "";
  try {
    const handledLocally = await bridge.runLocalCommand(text);
    if (!handledLocally) {
      await bridge.sendTypedTurn(text);
    }
  } catch (err) {
    modeSub.textContent = String(err);
  }
});

window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    e.preventDefault();
    if (expanded) {
      void setExpanded(false);
    }
    void bridge.stopRun();
  } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
    e.preventDefault();
    void setExpanded(!expanded);
  }
});

void subscribeSnapshot(render);
