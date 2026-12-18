import "./onboarding.css";
import brandWhite from "@brand/svg/gemdive-white.svg";
import { bridge, subscribeSnapshot } from "./bridge";
import type { TaskSnapshot } from "./types";

const logo = document.getElementById("onboardLogo") as HTMLImageElement;
logo.src = brandWhite;

const axBtn = document.getElementById("axBtn") as HTMLButtonElement;
const screenBtn = document.getElementById("screenBtn") as HTMLButtonElement;
const apiKeyInput = document.getElementById("apiKeyInput") as HTMLInputElement;
const saveKeyBtn = document.getElementById("saveKeyBtn") as HTMLButtonElement;
const deleteKeyBtn = document.getElementById("deleteKeyBtn") as HTMLButtonElement;
const keyStatus = document.getElementById("keyStatus")!;

async function refreshKeyStatus(): Promise<void> {
  const configured = await bridge.hasApiKey();
  keyStatus.textContent = configured
    ? "API key configured (Keychain or GEMINI_API_KEY)"
    : "Stored in macOS Keychain (or GEMINI_API_KEY)";
  deleteKeyBtn.hidden = !configured;
}

function render(snap: TaskSnapshot): void {
  axBtn.textContent = snap.permissions.accessibility ? "Granted" : "Grant";
  axBtn.classList.toggle("ok", snap.permissions.accessibility);
  screenBtn.textContent = snap.permissions.screenRecording ? "Granted" : "Grant";
  screenBtn.classList.toggle("ok", snap.permissions.screenRecording);
}

saveKeyBtn.addEventListener("click", async () => {
  const key = apiKeyInput.value.trim();
  if (!key) return;
  try {
    await bridge.saveApiKey(key);
    apiKeyInput.value = "";
    await refreshKeyStatus();
  } catch (err) {
    keyStatus.textContent = String(err);
  }
});

deleteKeyBtn.addEventListener("click", async () => {
  await bridge.deleteApiKey();
  await refreshKeyStatus();
});

axBtn.addEventListener("click", async () => {
  await bridge.requestAccessibility();
  await bridge.refreshPermissions();
});

screenBtn.addEventListener("click", async () => {
  await bridge.requestScreenRecording();
  await bridge.refreshPermissions();
});

document.getElementById("refreshBtn")?.addEventListener("click", async () => {
  await bridge.refreshPermissions();
  await refreshKeyStatus();
});

document.getElementById("doneBtn")?.addEventListener("click", () => {
  void bridge.hideOnboarding();
});

void refreshKeyStatus();
void subscribeSnapshot(render);
