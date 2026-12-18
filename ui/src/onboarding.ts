import "./onboarding.css";
import brandWhite from "@brand/svg/gemdive-white.svg";
import appIconPng from "@brand/icons/app-128.png";
import { bridge, subscribeSnapshot } from "./bridge";
import type { ApiKeyStatus, TaskSnapshot } from "./types";

const AI_STUDIO_URL = "https://aistudio.google.com/apikey";
const ULTRA_BENEFITS_URL = "https://developers.google.com/profile/help/benefits";

const logo = document.getElementById("onboardLogo") as HTMLImageElement;
logo.src = brandWhite;

const panels = [
  document.getElementById("step-0")!,
  document.getElementById("step-1")!,
  document.getElementById("step-2")!,
];
const stepDots = Array.from(document.querySelectorAll<HTMLButtonElement>(".step-dot"));
const backBtn = document.getElementById("backBtn") as HTMLButtonElement;
const skipBtn = document.getElementById("skipBtn") as HTMLButtonElement;
const testLiveBtn = document.getElementById("testLiveBtn") as HTMLButtonElement;
const nextBtn = document.getElementById("nextBtn") as HTMLButtonElement;

// Step 1 elements
const configuredBanner = document.getElementById("configuredBanner")!;
const cfgHint = document.getElementById("cfgHint")!;
const retestKeyBtn = document.getElementById("retestKeyBtn") as HTMLButtonElement;
const replaceKeyBtn = document.getElementById("replaceKeyBtn") as HTMLButtonElement;
const deleteKeyBtn = document.getElementById("deleteKeyBtn") as HTMLButtonElement;
const keyForm = document.getElementById("keyForm") as HTMLFormElement;
const apiKeyInput = document.getElementById("apiKeyInput") as HTMLInputElement;
const pasteBtn = document.getElementById("pasteBtn") as HTMLButtonElement;
const toggleVisBtn = document.getElementById("toggleVisBtn") as HTMLButtonElement;
const verifySaveBtn = document.getElementById("verifySaveBtn") as HTMLButtonElement;
const verifySpinner = document.getElementById("verifySpinner")!;
const verifyLabel = document.getElementById("verifyLabel")!;
const saveAnywayBtn = document.getElementById("saveAnywayBtn") as HTMLButtonElement;
const keyFeedback = document.getElementById("keyFeedback")!;

// Step 2 elements
const axGrantBtn = document.getElementById("axGrantBtn") as HTMLButtonElement;
const axSettingsBtn = document.getElementById("axSettingsBtn") as HTMLButtonElement;
const axOk = document.getElementById("axOk")!;
const screenGrantBtn = document.getElementById("screenGrantBtn") as HTMLButtonElement;
const screenSettingsBtn = document.getElementById("screenSettingsBtn") as HTMLButtonElement;
const screenOk = document.getElementById("screenOk")!;
const micGrantBtn = document.getElementById("micGrantBtn") as HTMLButtonElement;
const micSettingsBtn = document.getElementById("micSettingsBtn") as HTMLButtonElement;
const micOk = document.getElementById("micOk")!;
const dragHelperBar = document.getElementById("dragHelperBar")!;
const dragHelperIcon = document.getElementById("dragHelperIcon") as HTMLImageElement;
const pinDragHelperBtn = document.getElementById("pinDragHelperBtn") as HTMLButtonElement;
const revealFinderBtn = document.getElementById("revealFinderBtn") as HTMLButtonElement;
const permSummary = document.getElementById("permSummary")!;

dragHelperIcon.src = appIconPng;

// Step 3 elements
const summaryGrid = document.getElementById("summaryGrid")!;
const readyHeadline = document.getElementById("readyHeadline")!;
const readyFeedback = document.getElementById("readyFeedback")!;

let currentStep = 0;
let pollTimer: number | null = null;
let keyStatus: ApiKeyStatus = { configured: false, source: null, maskedHint: null };
let keyVerified = false;
let editingKey = false;
let latestSnap: TaskSnapshot | null = null;
let pendingOfflineKey = "";

function setFeedback(el: HTMLElement, kind: "ok" | "err" | "warn" | null, text = ""): void {
  if (!kind) {
    el.hidden = true;
    el.textContent = "";
    el.className = "feedback";
    return;
  }
  el.hidden = false;
  el.textContent = text;
  el.className = `feedback ${kind}`;
}

function setVerifying(busy: boolean, label = "Verify & Save"): void {
  verifySaveBtn.disabled = busy;
  retestKeyBtn.disabled = busy;
  verifySpinner.hidden = !busy;
  verifyLabel.textContent = busy ? "Verifying…" : label;
}

function renderKeyStatus(): void {
  if (keyStatus.configured) {
    configuredBanner.hidden = false;
    const src = keyStatus.source === "env" ? "GEMINI_API_KEY" : "macOS Keychain";
    cfgHint.textContent = `${src}${keyStatus.maskedHint ? ` · ${keyStatus.maskedHint}` : ""}`;
    deleteKeyBtn.hidden = keyStatus.source === "env";
    replaceKeyBtn.textContent = editingKey ? "Hide form" : "Replace";
    keyForm.hidden = !editingKey;
  } else {
    configuredBanner.hidden = true;
    editingKey = false;
    keyForm.hidden = false;
  }
  updateStepper();
  if (currentStep === 2) renderSummary();
}

function renderPermissions(): void {
  if (!latestSnap) return;
  const { accessibility, screenRecording, microphone } = latestSnap.permissions;

  axGrantBtn.hidden = accessibility;
  axSettingsBtn.hidden = accessibility;
  axOk.hidden = !accessibility;

  screenGrantBtn.hidden = screenRecording;
  screenSettingsBtn.hidden = screenRecording;
  screenOk.hidden = !screenRecording;

  micGrantBtn.hidden = microphone;
  micSettingsBtn.hidden = microphone;
  micOk.hidden = !microphone;

  const count = [accessibility, screenRecording, microphone].filter(Boolean).length;
  dragHelperBar.hidden = accessibility && screenRecording;
  if (count === 3) {
    stopPermPolling();
    void bridge.hidePermissionHelper();
  }
  permSummary.textContent =
    count === 3
      ? "✓ All 3 permissions granted."
      : `${count} of 3 granted — you can grant the rest anytime from the menu bar.`;

  updateStepper();
  if (currentStep === 2) renderSummary();
}

function renderSummary(): void {
  const perms = latestSnap?.permissions;
  const acpLinked = latestSnap?.engines.some((e) => e.id === "agy-acp" && e.status !== "offline");
  const items: Array<[string, boolean, string, string]> = [
    [
      "Gemini API",
      keyStatus.configured,
      keyVerified ? "✓ Verified" : "Saved",
      "Missing",
    ],
    ["Accessibility", Boolean(perms?.accessibility), "✓ Granted", "Not set"],
    ["Screen Recording", Boolean(perms?.screenRecording), "✓ Granted", "Not set"],
    ["Microphone", Boolean(perms?.microphone), "✓ Granted", "Not set"],
  ];

  summaryGrid.replaceChildren(
    ...items.map(([name, ok, okTxt, badTxt]) => {
      const tile = document.createElement("div");
      tile.className = "sum-tile";
      const label = document.createElement("span");
      label.textContent = name;
      const badge = document.createElement("span");
      badge.className = ok ? "badge-ok" : "badge-warn";
      badge.textContent = ok ? okTxt : badTxt;
      tile.append(label, badge);
      return tile;
    }),
  );

  const allGood = items.every(([, ok]) => ok);
  if (!keyStatus.configured) {
    readyHeadline.textContent = "Add your Gemini API key on Step 1 to connect.";
  } else if (allGood) {
    readyHeadline.textContent = acpLinked
      ? "All set — including Antigravity ACP."
      : "You’re ready to dive in.";
  } else {
    readyHeadline.textContent = "API key ready — grant permissions as needed.";
  }
}

function updateStepper(): void {
  const permsDone = Boolean(
    latestSnap?.permissions.accessibility &&
      latestSnap?.permissions.screenRecording &&
      latestSnap?.permissions.microphone,
  );
  const doneFlags = [keyStatus.configured, permsDone, keyStatus.configured && permsDone];

  stepDots.forEach((dot, i) => {
    if (i === currentStep) {
      dot.setAttribute("aria-current", "step");
    } else {
      dot.removeAttribute("aria-current");
    }
    dot.classList.toggle("done", i !== currentStep && doneFlags[i]);
  });

  backBtn.hidden = currentStep === 0;
  skipBtn.hidden = currentStep === 2;
  testLiveBtn.hidden = currentStep !== 2 || !keyStatus.configured;
  nextBtn.textContent =
    currentStep === 2 ? "Start using GemDive →" : currentStep === 0 ? "Continue to permissions →" : "Continue →";
}

function startPermPolling(): void {
  if (pollTimer !== null || currentStep !== 1) return;
  void bridge.refreshPermissions();
  pollTimer = window.setInterval(() => {
    void bridge.refreshPermissions();
  }, 1500);
}

function stopPermPolling(): void {
  if (pollTimer !== null) {
    window.clearInterval(pollTimer);
    pollTimer = null;
  }
}

function goToStep(step: number): void {
  currentStep = Math.max(0, Math.min(2, step));
  panels.forEach((p, i) => {
    p.hidden = i !== currentStep;
  });

  stopPermPolling();
  if (currentStep === 1 && !document.hidden) {
    startPermPolling();
  } else if (currentStep === 2) {
    setFeedback(readyFeedback, null);
    renderSummary();
  }
  updateStepper();
}

async function refreshKey(): Promise<void> {
  keyStatus = await bridge.apiKeyStatus();
  renderKeyStatus();
}

// Navigation
stepDots.forEach((dot, i) => dot.addEventListener("click", () => goToStep(i)));
backBtn.addEventListener("click", () => goToStep(currentStep - 1));
skipBtn.addEventListener("click", () => void bridge.hideOnboarding());
nextBtn.addEventListener("click", () => {
  if (currentStep < 2) {
    goToStep(currentStep + 1);
  } else {
    void bridge.hideOnboarding();
  }
});

// Step 1 handlers
document.getElementById("openAiStudio")?.addEventListener("click", () => {
  void bridge.openExternalUrl(AI_STUDIO_URL);
});
document.getElementById("openUltraLink")?.addEventListener("click", () => {
  void bridge.openExternalUrl(ULTRA_BENEFITS_URL);
});

pasteBtn.addEventListener("click", async () => {
  try {
    const text = (await navigator.clipboard.readText()).trim();
    if (text) {
      apiKeyInput.value = text;
      apiKeyInput.focus();
      setFeedback(keyFeedback, null);
    }
  } catch {
    apiKeyInput.focus();
    setFeedback(keyFeedback, "warn", "Press ⌘V to paste your API key into the field above.");
  }
});

toggleVisBtn.addEventListener("click", () => {
  const show = apiKeyInput.type === "password";
  apiKeyInput.type = show ? "text" : "password";
  toggleVisBtn.textContent = show ? "Hide" : "Show";
  toggleVisBtn.setAttribute("aria-pressed", String(show));
});

keyForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  const raw = apiKeyInput.value.trim();
  if (!raw) {
    setFeedback(keyFeedback, "warn", "Paste your Gemini API key first.");
    apiKeyInput.focus();
    return;
  }
  saveAnywayBtn.hidden = true;
  pendingOfflineKey = "";
  setVerifying(true);
  setFeedback(keyFeedback, null);
  try {
    const res = await bridge.verifyApiKey(raw);
    if (res.ok) {
      keyStatus = await bridge.saveApiKey(raw);
      keyVerified = true;
      editingKey = false;
      apiKeyInput.value = "";
      renderKeyStatus();
      setFeedback(keyFeedback, "ok", `${res.message} Saved to macOS Keychain.`);
    } else if (res.isNetworkError) {
      pendingOfflineKey = raw;
      saveAnywayBtn.hidden = false;
      setFeedback(keyFeedback, "warn", `${res.message} You can still save it for later.`);
    } else {
      setFeedback(keyFeedback, "err", res.message);
    }
  } catch (err) {
    setFeedback(keyFeedback, "err", String(err));
  } finally {
    setVerifying(false);
  }
});

saveAnywayBtn.addEventListener("click", async () => {
  if (!pendingOfflineKey) return;
  try {
    keyStatus = await bridge.saveApiKey(pendingOfflineKey);
    keyVerified = false;
    pendingOfflineKey = "";
    apiKeyInput.value = "";
    saveAnywayBtn.hidden = true;
    renderKeyStatus();
    setFeedback(keyFeedback, "warn", "Saved to macOS Keychain (unverified while offline).");
  } catch (err) {
    setFeedback(keyFeedback, "err", String(err));
  }
});

replaceKeyBtn.addEventListener("click", () => {
  editingKey = !editingKey;
  renderKeyStatus();
  if (editingKey) apiKeyInput.focus();
});

retestKeyBtn.addEventListener("click", async () => {
  setVerifying(true, "Verify & Save");
  setFeedback(keyFeedback, null);
  try {
    const res = await bridge.verifyApiKey();
    keyVerified = res.ok;
    renderKeyStatus();
    setFeedback(keyFeedback, res.ok ? "ok" : res.isNetworkError ? "warn" : "err", res.message);
  } finally {
    setVerifying(false);
  }
});

deleteKeyBtn.addEventListener("click", async () => {
  await bridge.deleteApiKey();
  keyVerified = false;
  saveAnywayBtn.hidden = true;
  await refreshKey();
  setFeedback(keyFeedback, null);
});

// Step 2 handlers
axGrantBtn.addEventListener("click", async () => {
  await bridge.requestAccessibility();
});
axSettingsBtn.addEventListener("click", () => {
  void bridge.openPrivacySettings("accessibility");
  void bridge.showPermissionHelper("accessibility");
});
screenGrantBtn.addEventListener("click", async () => {
  await bridge.requestScreenRecording();
});
screenSettingsBtn.addEventListener("click", () => {
  void bridge.openPrivacySettings("screen");
  void bridge.showPermissionHelper("screen");
});
dragHelperIcon.addEventListener("dragstart", (e) => {
  e.preventDefault();
  void bridge.startAppDrag().catch(() => {
    void bridge.revealAppInFinder();
  });
});
pinDragHelperBtn.addEventListener("click", () => {
  const pane = latestSnap?.permissions.accessibility ? "screen" : "accessibility";
  void bridge.showPermissionHelper(pane);
});
revealFinderBtn.addEventListener("click", () => {
  void bridge.revealAppInFinder();
});
micGrantBtn.addEventListener("click", async () => {
  await bridge.requestMicrophone();
});
micSettingsBtn.addEventListener("click", () => {
  void bridge.openPrivacySettings("microphone");
});

// Step 3 quick Live test
testLiveBtn.addEventListener("click", async () => {
  testLiveBtn.disabled = true;
  testLiveBtn.textContent = "Testing…";
  setFeedback(readyFeedback, null);
  try {
    const id = await bridge.connectLive("duplex-1");
    await bridge.disconnectLive();
    setFeedback(
      readyFeedback,
      "ok",
      `Connected to Gemini Live Duplex 1 (${id.slice(0, 12)}…) and closed cleanly.`,
    );
  } catch (err) {
    setFeedback(readyFeedback, "err", `Live test failed: ${String(err)}`);
  } finally {
    testLiveBtn.disabled = false;
    testLiveBtn.textContent = "Test Live";
  }
});

document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    stopPermPolling();
  } else if (currentStep === 1) {
    startPermPolling();
  }
});
window.addEventListener("focus", () => {
  void refreshKey();
  void bridge.refreshPermissions();
  if (currentStep === 1) startPermPolling();
});
window.addEventListener("beforeunload", stopPermPolling);

void (async () => {
  await refreshKey();
  await subscribeSnapshot((snap) => {
    latestSnap = snap;
    renderPermissions();
  });
  // Jump straight to Permissions if the API key is already configured on launch.
  if (keyStatus.configured) {
    goToStep(1);
  } else {
    goToStep(0);
  }
})();
