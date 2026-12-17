import "./dock.css";
import { bridge, subscribeSnapshot } from "./bridge";
import type { Mode, TaskSnapshot } from "./types";

const wave = document.getElementById("wave")!;
const modeTitle = document.getElementById("modeTitle")!;
const modeSub = document.getElementById("modeSub")!;
const actionBtn = document.getElementById("actionBtn") as HTMLButtonElement;
const modeButtons = Array.from(
  document.querySelectorAll<HTMLButtonElement>("[data-mode]"),
);

let latest: TaskSnapshot | null = null;

function render(snap: TaskSnapshot): void {
  latest = snap;
  modeTitle.textContent = snap.statusTitle;
  modeSub.textContent = snap.statusSubtitle;

  const isPaused = snap.phase === "paused";
  const isLive = !snap.standby && !isPaused && snap.phase !== "stopped";
  wave.className = `wave ${isPaused ? "paused" : isLive ? "live" : "idle"}`;
  modeTitle.classList.toggle("paused", isPaused);

  for (const btn of modeButtons) {
    btn.setAttribute("aria-pressed", String(!snap.standby && btn.dataset.mode === snap.mode));
  }

  if (snap.standby) {
    actionBtn.textContent = "Ask";
    actionBtn.className = "dock-action muted";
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
  } else if (latest.phase === "paused") {
    void bridge.resumeRun();
  } else {
    void bridge.stopRun();
  }
});

window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    e.preventDefault();
    void bridge.stopRun();
  }
});

void subscribeSnapshot(render);
