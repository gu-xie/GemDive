import "./dock.css";
import { createVoiceTipTracker } from "./voiceTips";
import { bridge, subscribeSnapshot } from "./bridge";
import type { Mode, TaskSnapshot } from "./types";

const orbBtn = document.getElementById("orbBtn") as HTMLButtonElement;
const wave = document.getElementById("wave")!;
const modeTitle = document.getElementById("modeTitle")!;
const captions = document.getElementById("captions")!;
const captionSpeaker = document.getElementById("captionSpeaker")!;
const captionText = document.getElementById("captionText")!;

// Show only the current turn, trimmed to its latest words so it fits two lines.
const CAPTION_MAX_CHARS = 150;
function latestWords(text: string): string {
  if (text.length <= CAPTION_MAX_CHARS) return text;
  const tail = text.slice(-CAPTION_MAX_CHARS);
  const space = tail.indexOf(" ");
  return `…${space > 0 && space < 30 ? tail.slice(space + 1) : tail}`;
}
const voiceTip = document.getElementById("voiceTip")!;
const voiceExamples = document.getElementById("voiceExamples")!;
const planTip = document.getElementById("planTip")!;
const modeSub = document.getElementById("modeSub")!;
const island = document.getElementById("island")!;
const shareChip = document.getElementById("shareChip")!;
const taskRow = document.getElementById("taskRow")!;
const taskGoal = document.getElementById("taskGoal")!;
const taskStep = document.getElementById("taskStep")!;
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
let hovering = false;
let modeMenuOpen = false;

const COMPACT_WIDTH = 420;
const WIDE_WIDTH = 600;
let lastSize = "";

// The window is exactly the island's size (it carries the native blur), so
// pick a width from what is showing and send the measured height to Rust.
function pushSize(): void {
  const width = island.classList.contains("wide") ? WIDE_WIDTH : COMPACT_WIDTH;
  const height = Math.ceil(island.getBoundingClientRect().height);
  const key = `${width}x${height}`;
  if (key !== lastSize) {
    lastSize = key;
    void bridge.setDockSize(width, height);
  }
}

new ResizeObserver(pushSize).observe(island);

function syncLayout(): void {
  const standby = latest?.standby ?? true;
  const focusInside = document.activeElement !== document.body &&
    island.contains(document.activeElement);
  const needsControls = expanded || hovering || focusInside || modeMenuOpen;
  island.classList.toggle("show-controls", needsControls);
  orbBtn.setAttribute("aria-expanded", String(needsControls));
  const busyCap = !shareChip.hidden || !pauseBtn.hidden;
  const wide = needsControls || busyCap || !captions.hidden || !briefCard.hidden || !taskRow.hidden ||
    !voiceTip.hidden || expanded;
  island.classList.toggle("wide", wide);
  island.classList.toggle("expanded", wide && (needsControls || !captions.hidden || !taskRow.hidden ||
    !briefCard.hidden || !voiceTip.hidden || expanded));
  island.style.setProperty("--island-w", `${wide ? WIDE_WIDTH : COMPACT_WIDTH}px`);
  island.classList.toggle("standby", standby);
  pushSize();
}

async function setExpanded(next: boolean): Promise<void> {
  expanded = next;
  typedBar.hidden = !next;
  typeToggle.setAttribute("aria-pressed", String(next));
  void bridge.setDockPinned(next);
  syncLayout();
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
      modeSub.textContent = "Review the plan below to begin";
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
  // The bridge sends one speaker's current turn as "You: …" or "Gem: …".
  const turn = (caption ?? "").split("\n").filter(Boolean).pop() ?? "";
  const fromGem = turn.startsWith("Gem:");
  const words = latestWords(turn.replace(/^(You|Gem):\s*/, ""));
  captions.classList.toggle("gem", fromGem);
  captionSpeaker.textContent = fromGem ? "Gem" : "You";
  if (captionText.textContent !== words) {
    captionText.textContent = words;
    captionText.title = turn;
  }
  // The caption is the conversation, so drop the status subtitle while one
  // shows, and say whose turn it is in the title.
  modeSub.hidden = Boolean(caption) && !isRunning && !isPaused;
  if (fromGem && caption) {
    modeTitle.textContent = modeTitle.textContent.replace("Listening", "Gem replying");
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
    sessionApproveBtn.hidden = !snap.liveConnected;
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
  const working = (isRunning || isPaused) && Boolean(snap.activeBrief);
  taskRow.hidden = !working;
  if (working && isRunning && !snap.sessionApproved) {
    // The task row already shows the goal, so use the status line for how to pause.
    modeSub.textContent = "Say “Pause” or press Esc ×2 to stop";
    modeSub.title = modeSub.textContent;
  }
  if (working && snap.activeBrief) {
    const action = isRunning && snap.overlay.pill !== "Do · Active"
      ? snap.overlay.pill?.trim()
      : null;
    taskGoal.textContent = action || snap.activeBrief.goal;
    taskGoal.title = action
      ? `${action} · Approved plan: ${snap.activeBrief.goal}`
      : snap.activeBrief.goal;
    taskStep.textContent = isPaused
      ? `Paused · step ${snap.completedSteps + 1}`
      : `${snap.completedSteps} actions sent`;
  }
  const sharing = !snap.standby && snap.liveConnected &&
    (snap.mode === "watch" || snap.mode === "do") && snap.permissions.screenRecording;
  shareChip.hidden = !sharing;
  const lastLine = turn;
  island.classList.toggle("mode-talk", snap.mode === "talk");
  island.classList.toggle("mode-watch", snap.mode === "watch");
  island.classList.toggle("mode-do", snap.mode === "do");
  island.classList.toggle("live", isLiveWave || isPaused || isReady || Boolean(snap.liveConnecting));
  island.classList.toggle("speaking", isLiveWave && lastLine.startsWith("Gem:"));
  island.classList.toggle("paused", isPaused);
  island.classList.toggle("review", isReady);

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

  actionBtn.hidden = false;
  if (missingKey) {
    actionBtn.textContent = "Open Setup";
    actionBtn.className = "dock-action muted";
  } else if (snap.standby || isStopped) {
    actionBtn.textContent = "Ask";
    actionBtn.className = "dock-action muted";
  } else if (isReady) {
    actionBtn.textContent = "Approve once";
    actionBtn.className = "dock-action approve";
    // The plan card below carries Cancel and Approve, so don't repeat them here.
    actionBtn.hidden = true;
  } else if (isPaused) {
    actionBtn.textContent = "Resume";
    actionBtn.className = "dock-action resume";
  } else {
    actionBtn.textContent = "■ Stop · Esc×2";
    actionBtn.className = "dock-action";
  }
  syncLayout();
}

orbBtn.addEventListener("click", () => {
  modeMenuOpen = !modeMenuOpen;
  void bridge.setDockPinned(modeMenuOpen || expanded || hovering);
  syncLayout();
});

for (const btn of modeButtons) {
  btn.addEventListener("click", () => {
    modeMenuOpen = false;
    void bridge.setMode(btn.dataset.mode as Mode);
    syncLayout();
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
  if (latest?.phase === "ready" && latest.activeBrief && latest.liveConnected) {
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
    } else if (modeMenuOpen) {
      modeMenuOpen = false;
      void bridge.setDockPinned(hovering);
      syncLayout();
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

let leaveTimer: number | undefined;
document.body.addEventListener("mouseenter", () => {
  window.clearTimeout(leaveTimer);
  hovering = true;
  syncLayout();
  void bridge.setDockPinned(true);
});
document.body.addEventListener("mouseleave", () => {
  // A short grace period stops the controls flickering at the island's edge.
  window.clearTimeout(leaveTimer);
  leaveTimer = window.setTimeout(() => {
    hovering = false;
    syncLayout();
  }, 250);
  if (!expanded && !modeMenuOpen) {
    void bridge.setDockPinned(false);
  }
});

island.addEventListener("focusin", syncLayout);
island.addEventListener("focusout", () => window.setTimeout(syncLayout, 0));

void subscribeSnapshot(render);
