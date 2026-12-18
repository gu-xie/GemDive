import "./consent.css";
import markSvg from "@brand/svg/gemdive-mark.svg";
import { bridge, subscribeSnapshot } from "./bridge";
import type { ApprovalChannel, ConsentRequest, TaskSnapshot } from "./types";

const sheetMark = document.getElementById("sheetMark") as HTMLImageElement;
sheetMark.src = markSvg;

const effectPill = document.getElementById("effectPill")!;
const sheetQuestion = document.getElementById("sheetQuestion")!;
const targetContext = document.getElementById("targetContext")!;
const cropPreview = document.getElementById("cropPreview") as HTMLImageElement;
const sheetSummary = document.getElementById("sheetSummary")!;
const sheetRule = document.getElementById("sheetRule")!;
const cancelBtn = document.getElementById("cancelBtn") as HTMLButtonElement;
const allowBtn = document.getElementById("allowBtn") as HTMLButtonElement;

let activeRequest: ConsentRequest | null = null;

function render(snap: TaskSnapshot): void {
  activeRequest = snap.pendingConsent;
  if (!activeRequest) return;

  const { effect, label } = activeRequest.proposal;
  effectPill.textContent = `effect: ${effect}`;
  effectPill.className = `effect-pill mono${effect === "send" ? " send" : ""}`;
  sheetQuestion.textContent = label;
  targetContext.textContent = activeRequest.targetContext;
  if (activeRequest.cropDataUrl) {
    cropPreview.src = activeRequest.cropDataUrl;
    cropPreview.hidden = false;
  } else {
    cropPreview.hidden = true;
    cropPreview.removeAttribute("src");
  }
  sheetSummary.textContent = activeRequest.summary;
  sheetRule.textContent = activeRequest.voiceAllowed
    ? "Say “Allow” or click · re-checks pixel patch before click"
    : "Click or key required · voice approval disabled for payments and deletions";

  const isDanger = effect === "pay" || effect === "delete";
  allowBtn.textContent = effect === "pay" ? "Confirm & pay" : effect === "delete" ? "Confirm delete" : "Allow once";
  allowBtn.className = `btn-allow${isDanger ? " danger" : ""}`;
}

function decide(approved: boolean, channel: ApprovalChannel): void {
  if (!activeRequest) return;
  void bridge.decideConsent(activeRequest.id, approved, channel);
}

cancelBtn.addEventListener("click", () => decide(false, "click"));
allowBtn.addEventListener("click", () => decide(true, "click"));

window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    e.preventDefault();
    decide(false, "key");
  } else if (e.key === "Enter" && !e.repeat) {
    e.preventDefault();
    decide(true, "key");
  }
});

void subscribeSnapshot(render);
