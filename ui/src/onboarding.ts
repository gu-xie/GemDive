import "./onboarding.css";
import brandWhite from "@brand/svg/gemdive-white.svg";
import { bridge, subscribeSnapshot } from "./bridge";
import type { TaskSnapshot } from "./types";

const logo = document.getElementById("onboardLogo") as HTMLImageElement;
logo.src = brandWhite;

const axBtn = document.getElementById("axBtn") as HTMLButtonElement;
const screenBtn = document.getElementById("screenBtn") as HTMLButtonElement;

function render(snap: TaskSnapshot): void {
  axBtn.textContent = snap.permissions.accessibility ? "Granted" : "Grant";
  axBtn.classList.toggle("ok", snap.permissions.accessibility);
  screenBtn.textContent = snap.permissions.screenRecording ? "Granted" : "Grant";
  screenBtn.classList.toggle("ok", snap.permissions.screenRecording);
}

axBtn.addEventListener("click", async () => {
  await bridge.requestAccessibility();
  await bridge.refreshPermissions();
});

screenBtn.addEventListener("click", async () => {
  await bridge.requestScreenRecording();
  await bridge.refreshPermissions();
});

document.getElementById("refreshBtn")?.addEventListener("click", () => {
  void bridge.refreshPermissions();
});

document.getElementById("doneBtn")?.addEventListener("click", () => {
  void bridge.hideOnboarding();
});

void subscribeSnapshot(render);
