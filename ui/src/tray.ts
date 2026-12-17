import "./tray.css";
import brandWhite from "@brand/svg/gemdive-white.svg";
import { bridge, subscribeSnapshot } from "./bridge";
import type { Mode, OverlayVisualState, TaskSnapshot } from "./types";

const brandLogo = document.getElementById("brandLogo") as HTMLImageElement;
brandLogo.src = brandWhite;

const enginesEl = document.getElementById("engines")!;
const permAx = document.getElementById("permAx") as HTMLButtonElement;
const permScreen = document.getElementById("permScreen") as HTMLButtonElement;
const devPanel = document.getElementById("devPanel")!;
const devStatus = document.getElementById("devStatus")!;
const modeButtons = Array.from(
  document.querySelectorAll<HTMLButtonElement>(".seg [data-mode]"),
);

function render(snap: TaskSnapshot): void {
  for (const btn of modeButtons) {
    btn.setAttribute("aria-pressed", String(!snap.standby && btn.dataset.mode === snap.mode));
  }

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

  devPanel.hidden = !snap.devMode;
}

for (const btn of modeButtons) {
  btn.addEventListener("click", () => {
    void bridge.setMode(btn.dataset.mode as Mode);
  });
}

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

void subscribeSnapshot(render);
