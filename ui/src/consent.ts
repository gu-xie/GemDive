import "./consent.css";
import markSvg from "@brand/svg/gemdive-mark.svg";
import { createVoiceTipTracker } from "./voiceTips";
import { bridge, subscribeSnapshot } from "./bridge";
import type { ApprovalChannel, ConsentRequest, TaskSnapshot } from "./types";

const FOCUS_GUARD_MS = 350;

const sheetMark = document.getElementById("sheetMark") as HTMLImageElement;
sheetMark.src = markSvg;

const effectPill = document.getElementById("effectPill")!;
const expiryText = document.getElementById("expiryText")!;
const sheetQuestion = document.getElementById("sheetQuestion")!;
const targetContext = document.getElementById("targetContext")!;
const cropPreview = document.getElementById("cropPreview") as HTMLImageElement;
const sheetSummary = document.getElementById("sheetSummary")!;
const sheetRule = document.getElementById("sheetRule")!;
const cancelBtn = document.getElementById("cancelBtn") as HTMLButtonElement;
const allowBtn = document.getElementById("allowBtn") as HTMLButtonElement;

let activeRequest: ConsentRequest | null = null;
let shownAtMs = 0;
let countdownTimer: number | null = null;

function stopCountdown(): void {
  if (countdownTimer !== null) {
    window.clearInterval(countdownTimer);
    countdownTimer = null;
  }
}

function updateCountdown(): void {
  if (!activeRequest) {
    expiryText.textContent = "";
    return;
  }
  const remSec = Math.max(0, Math.ceil((activeRequest.expiresAtMs - Date.now()) / 1000));
  expiryText.textContent = `${remSec}s`;
  if (remSec === 0) {
    stopCountdown();
  }
}

function clearSheet(): void {
  activeRequest = null;
  stopCountdown();
  sheetQuestion.textContent = "Review pending action";
  targetContext.textContent = "";
  sheetSummary.textContent = "";
  sheetRule.textContent = "";
  expiryText.textContent = "";
  cropPreview.hidden = true;
  cropPreview.removeAttribute("src");
}

const showVoiceTip = createVoiceTipTracker();

function render(snap: TaskSnapshot): void {
  const next = snap.pendingConsent;
  if (!next) {
    showVoiceTip("");
    clearSheet();
    return;
  }
  const isNew = activeRequest?.id !== next.id;
  activeRequest = next;

  const { effect, label } = next.proposal;
  effectPill.textContent = `effect: ${effect}`;
  effectPill.className = `effect-pill mono${effect === "send" ? " send" : ""}`;
  sheetQuestion.textContent = label;
  targetContext.textContent = next.targetContext;
  if (next.cropDataUrl) {
    cropPreview.src = next.cropDataUrl;
    cropPreview.hidden = false;
  } else {
    cropPreview.hidden = true;
    cropPreview.removeAttribute("src");
  }
  sheetSummary.textContent = next.summary;
  const canSpeak = next.voiceAllowed && effect === "send" && snap.liveConnected &&
    !snap.standby && !snap.liveConnecting && snap.permissions.microphone;
  sheetRule.textContent = canSpeak
    ? "Say “Approve send” or click Allow once."
    : "Click or press ⌘↩ to approve. Voice approval is unavailable.";

  const isDanger = effect === "pay" || effect === "delete";
  allowBtn.textContent =
    effect === "pay" ? "Confirm & pay" : effect === "delete" ? "Confirm delete" : "Allow once";
  allowBtn.className = `btn-allow${isDanger ? " danger" : ""}`;

  if (isNew) {
    shownAtMs = Date.now();
    // Safe default focus on Cancel so accidental Enter/Space cannot approve.
    cancelBtn.focus();
    stopCountdown();
    updateCountdown();
    countdownTimer = window.setInterval(updateCountdown, 1000);
  }
}

function decide(approved: boolean, channel: ApprovalChannel): void {
  if (!activeRequest) return;
  if (approved && channel === "key" && Date.now() - shownAtMs < FOCUS_GUARD_MS) {
    return;
  }
  void bridge.decideConsent(activeRequest.id, approved, channel);
}

cancelBtn.addEventListener("click", (e) => {
  const channel: ApprovalChannel = e.detail === 0 ? "key" : "click";
  decide(false, channel);
});

allowBtn.addEventListener("click", (e) => {
  const channel: ApprovalChannel = e.detail === 0 ? "key" : "click";
  decide(true, channel);
});

window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    e.preventDefault();
    decide(false, "key");
  } else if (e.key === "Enter" && e.metaKey && !e.repeat) {
    e.preventDefault();
    decide(true, "key");
  } else if (e.key === "Tab") {
    // Keep keyboard focus trapped inside the two dialog buttons.
    e.preventDefault();
    if (document.activeElement === cancelBtn) {
      allowBtn.focus();
    } else {
      cancelBtn.focus();
    }
  }
});

window.addEventListener("beforeunload", stopCountdown);

void subscribeSnapshot(render);
