import "./perm-helper.css";
import { listen } from "@tauri-apps/api/event";
import appIconPng from "@brand/icons/app-128.png";
import { bridge, subscribeSnapshot } from "./bridge";
import type { TaskSnapshot } from "./types";

type HelperPane = "accessibility" | "screen";

const card = document.getElementById("helperCard")!;
const paneLabel = document.getElementById("paneLabel")!;
const dragTile = document.getElementById("dragTile")!;
const appIcon = document.getElementById("appIcon") as HTMLImageElement;
const headline = document.getElementById("headline")!;
const subcopy = document.getElementById("subcopy")!;
const statusText = document.getElementById("statusText")!;
const closeBtn = document.getElementById("closeBtn") as HTMLButtonElement;
const finderBtn = document.getElementById("finderBtn") as HTMLButtonElement;

appIcon.src = appIconPng;

let activePane: HelperPane = "accessibility";
let latestSnap: TaskSnapshot | null = null;
let autoHideTimer: number | null = null;
let wasGranted = false;

function isGranted(snap: TaskSnapshot | null): boolean {
  if (!snap) return false;
  return activePane === "accessibility"
    ? snap.permissions.accessibility
    : snap.permissions.screenRecording;
}

function render(): void {
  const title = activePane === "accessibility" ? "Accessibility" : "Screen Recording";
  paneLabel.textContent = title;
  const granted = isGranted(latestSnap);
  card.classList.toggle("granted", granted);

  if (granted) {
    headline.textContent = `${title} granted`;
    subcopy.textContent =
      activePane === "screen"
        ? "macOS may ask to restart GemDive before screen sharing starts."
        : "You’re all set — closing helper.";
    statusText.textContent = "✓ Granted";
    if (!wasGranted) {
      wasGranted = true;
      if (autoHideTimer !== null) window.clearTimeout(autoHideTimer);
      autoHideTimer = window.setTimeout(() => {
        autoHideTimer = null;
        void bridge.hidePermissionHelper();
      }, 1400);
    }
  } else {
    wasGranted = false;
    headline.textContent = "Drop into System Settings";
    subcopy.textContent = `Drag the icon into the ${title} list, then toggle it on.`;
    statusText.textContent = "Waiting for toggle…";
  }
}

dragTile.addEventListener("dragstart", (e) => {
  e.preventDefault();
  statusText.textContent = "Dragging GemDive.app…";
  void bridge.startAppDrag().catch(() => {
    statusText.textContent = "Use Show in Finder below";
  });
});

finderBtn.addEventListener("click", () => {
  void bridge.revealAppInFinder();
});

closeBtn.addEventListener("click", () => {
  if (autoHideTimer !== null) {
    window.clearTimeout(autoHideTimer);
    autoHideTimer = null;
  }
  void bridge.hidePermissionHelper();
});

window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    void bridge.hidePermissionHelper();
  }
});

// Keep polling gently while the helper is visible behind/beside System Settings.
window.setInterval(() => {
  if (!document.hidden) {
    void bridge.refreshPermissions();
  }
}, 1500);

void listen<string>("gemdive://perm-helper-pane", (ev) => {
  activePane = ev.payload === "screen" ? "screen" : "accessibility";
  wasGranted = false;
  if (autoHideTimer !== null) {
    window.clearTimeout(autoHideTimer);
    autoHideTimer = null;
  }
  render();
});

void subscribeSnapshot((snap) => {
  latestSnap = snap;
  render();
});
