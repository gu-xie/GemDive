import "./dock.css";
import { createVoiceTipTracker } from "./voiceTips";
import { bridge, subscribeSnapshot } from "./bridge";
import type { Mode, TaskSnapshot } from "./types";

const wave = document.getElementById("wave")!;
const modeTitle = document.getElementById("modeTitle")!;
const captions = document.getElementById("captions")!;
const voiceTip = document.getElementById("voiceTip")!;
const voiceExamples = document.getElementById("voiceExamples")!;
const planTip = document.getElementById("planTip")!;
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
const sessionApproveBtn = document.getElementById("sessionApproveBtn") as HTMLButtonElement;
const sessionNote = document.getElementById("sessionNote")!;
const briefApproveBtn = document.getElementById("briefApproveBtn") as HTMLButtonElement;
const modeButtons = Array.from(
  document.querySelectorAll<HTMLButtonElement>("[data-mode]"),
);

let latest: TaskSnapshot | null = null;
let expanded = false;
let lastRequestedHeight = 86;

function syncDockHeight(showBrief: boolean): void {
  let target = 86;
  if (!captions.hidden) target += 92;
  if (!voiceTip.hidden) target += 38;
  if (expanded) target += 48;
  if (showBrief) target += 198;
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

// Keep suggestions stable while transcript fragments arrive. The plan card and
// consent sheet provide their own instructions during review.
function voiceExamplesFor(snap: TaskSnapshot): string {
  if (snap.pendingConsent || snap.phase === "ready" || snap.phase === "stopped") return "";
  if (snap.phase === "paused") return "“Resume”  ·  “Keep going”  ·  “Stop”";
  if (snap.phase === "running") return "“Pause”  ·  “Hold on”  ·  “Stop”";
  switch (snap.mode) {
    case "talk": return "“Help me brainstorm”  ·  “Keep it short”  ·  “Stop”";
    case "watch": return "“What’s on my screen?”  ·  “Where do I click?”  ·  “Stop”";
    case "do": return "“Open Safari”  ·  “Find the search box”  ·  “Stop”";
  }
}

const showVoiceTip = createVoiceTipTracker();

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
    } else if (snap.liveError && !snap.liveConnected) {
      modeSub.textContent = snap.liveError;
    } else {
      modeSub.textContent = snap.statusSubtitle;
    }
  }
  if (snap.sessionApproved && !isPaused && !isReady && !snap.standby) {
    modeSub.textContent = "Session approved · Stop to revoke";
  }
  modeSub.title = modeSub.textContent ?? "";

  const canSpeak = !snap.standby && snap.liveConnected && !snap.liveConnecting &&
    snap.apiKeyConfigured && snap.permissions.microphone;
  const examples = canSpeak ? voiceExamplesFor(snap) : "";
  const plan = canSpeak && isReady && snap.mode === "do";
  const kind = isPaused || isRunning ? snap.phase : snap.mode;
  const show = plan
    ? showVoiceTip("plan", `plan-${snap.activeBrief!.revision}`)
    : showVoiceTip(examples ? kind : "");
  voiceTip.hidden = !examples || !show;
  if (voiceExamples.textContent !== examples) voiceExamples.textContent = examples;
  planTip.hidden = !plan || !show;

  const caption = !snap.standby && snap.liveConnected && !isReady ? snap.transcript : null;
  captions.hidden = !caption;
  if (captions.textContent !== (caption ?? "")) {
    const atEnd = captions.scrollHeight - captions.scrollTop - captions.clientHeight < 6;
    const newSpeaker = captions.textContent?.startsWith("Gem:") !== caption?.startsWith("Gem:");
    captions.textContent = caption ?? "";
    if (atEnd || newSpeaker) captions.scrollTop = captions.scrollHeight;
  }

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
    sessionApproveBtn.hidden = snap.mode !== "do" || !snap.liveConnected;
    sessionNote.hidden = sessionApproveBtn.hidden;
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
    actionBtn.textContent = "Approve once";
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

sessionApproveBtn.addEventListener("click", () => {
  if (latest?.phase === "ready" && latest.activeBrief && latest.mode === "do" && latest.liveConnected) {
    void bridge.approveBrief(latest.activeBrief.revision, true);
  }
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
