import "./onboarding.css";
import brandInk from "@brand/svg/gemdive-ink.svg";
import brandWhite from "@brand/svg/gemdive-white.svg";
import appIconPng from "@brand/icons/app-128.png";
import { bridge, subscribeSnapshot } from "./bridge";
import { findVoice, VOICE_PRESETS, voicePreviewUrl, type VoicePreset } from "./voices";
import type { ApiKeyStatus, AppSettings, TaskSnapshot } from "./types";

const AI_STUDIO_URL = "https://aistudio.google.com/apikey";
const ULTRA_BENEFITS_URL = "https://developers.google.com/profile/help/benefits";

const wizard = document.getElementById("wizard")!;
const logo = document.getElementById("onboardLogo") as HTMLImageElement;
const darkScheme = window.matchMedia("(prefers-color-scheme: dark)");
function syncThemeLogo(): void {
  logo.src = darkScheme.matches ? brandWhite : brandInk;
}
syncThemeLogo();
darkScheme.addEventListener("change", syncThemeLogo);

const panels = [
  document.getElementById("step-0")!,
  document.getElementById("step-1")!,
  document.getElementById("step-2")!,
  document.getElementById("step-3")!,
];
const LAST_STEP = panels.length - 1;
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

// Step 3 elements (Voice Showcase)
const voiceStage = document.getElementById("voiceStage")!;
const voiceOrb = document.getElementById("voiceOrb")!;
const voiceStageName = document.getElementById("voiceStageName")!;
const voiceStageTrait = document.getElementById("voiceStageTrait")!;
const voiceStageTag = document.getElementById("voiceStageTag")!;
const previewVoiceBtn = document.getElementById("previewVoiceBtn") as HTMLButtonElement;
const previewVoiceSpinner = document.getElementById("previewVoiceSpinner")!;
const previewVoiceLabel = document.getElementById("previewVoiceLabel")!;
const shuffleVoiceBtn = document.getElementById("shuffleVoiceBtn") as HTMLButtonElement;
const voiceGrid = document.getElementById("voiceGrid")!;
const voiceFeedback = document.getElementById("voiceFeedback")!;

// Step 4 elements (Ready)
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
let appSettings: AppSettings | null = null;
let selectedVoice: VoicePreset = VOICE_PRESETS[0];
let previewingVoice = false;
let previewSeq = 0;
let previewAudioCtx: AudioContext | null = null;
let previewSource: AudioBufferSourceNode | null = null;
const previewBufferCache = new Map<string, AudioBuffer>();
let voiceSaveQueue: Promise<void> = Promise.resolve();
const voiceButtons = new Map<string, HTMLButtonElement>();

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
  if (currentStep === 2) updateVoicePreviewAvailability();
  if (currentStep === LAST_STEP) renderSummary();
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
  if (currentStep === LAST_STEP) renderSummary();
}

function applyVoiceVars(el: HTMLElement, voice: VoicePreset): void {
  el.style.setProperty("--v-a", voice.colorA);
  el.style.setProperty("--v-b", voice.colorB);
  el.style.setProperty("--v-glow", voice.glow);
}

function stopVoicePreview(): void {
  previewSeq += 1;
  if (previewSource) {
    try {
      previewSource.onended = null;
      previewSource.stop();
      previewSource.disconnect();
    } catch {
      // Source may have already finished.
    }
    previewSource = null;
  }
  previewingVoice = false;
  voiceStage.classList.remove("playing");
  updateVoicePreviewAvailability();
}

async function loadPreviewBuffer(voiceName: string): Promise<AudioBuffer> {
  const key = voiceName.toLowerCase();
  const cached = previewBufferCache.get(key);
  if (cached) return cached;
  const ctx = previewAudioCtx ?? new AudioContext();
  previewAudioCtx = ctx;
  const resp = await fetch(voicePreviewUrl(voiceName));
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status}`);
  }
  const bytes = await resp.arrayBuffer();
  const decoded = await ctx.decodeAudioData(bytes);
  previewBufferCache.set(key, decoded);
  return decoded;
}

function updateVoicePreviewAvailability(): void {
  previewVoiceBtn.disabled = false;
  previewVoiceSpinner.hidden = true;
  previewVoiceLabel.textContent = previewingVoice ? "■ Stop" : "▶ Preview";
}

function renderVoiceStage(animate = false): void {
  applyVoiceVars(voiceStage, selectedVoice);
  applyVoiceVars(wizard, selectedVoice);
  voiceStageName.textContent = selectedVoice.name;
  voiceStageTrait.textContent = selectedVoice.trait;
  voiceStageTag.textContent = selectedVoice.tagline;
  if (animate) {
    voiceOrb.classList.remove("pop");
    void voiceOrb.offsetWidth;
    voiceOrb.classList.add("pop");
  }
  for (const [name, btn] of voiceButtons) {
    const active = name === selectedVoice.name;
    btn.setAttribute("aria-checked", String(active));
    btn.tabIndex = active ? 0 : -1;
  }
}

function persistSelectedVoice(name: string): Promise<void> {
  voiceSaveQueue = voiceSaveQueue.then(async () => {
    const base = appSettings ?? (await bridge.getSettings().catch(() => null));
    if (!base) return;
    if (base.voiceName === name) return;
    appSettings = await bridge.updateSettings({ ...base, voiceName: name }).catch(() => ({
      ...base,
      voiceName: name,
    }));
  });
  return voiceSaveQueue;
}

function selectVoice(voice: VoicePreset, focusCard = false): void {
  const changed = voice.name !== selectedVoice.name;
  if (changed && previewingVoice) {
    stopVoicePreview();
  }
  selectedVoice = voice;
  renderVoiceStage(changed);
  setFeedback(voiceFeedback, null);
  void persistSelectedVoice(voice.name);
  if (focusCard) {
    voiceButtons.get(voice.name)?.focus();
  }
  if (currentStep === LAST_STEP) renderSummary();
}

function buildVoiceGrid(): void {
  const cards = VOICE_PRESETS.map((voice, idx) => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "voice-card";
    btn.setAttribute("role", "radio");
    btn.setAttribute("aria-checked", String(voice.name === selectedVoice.name));
    btn.tabIndex = voice.name === selectedVoice.name ? 0 : -1;
    applyVoiceVars(btn, voice);

    const top = document.createElement("div");
    top.className = "voice-card-top";
    const gem = document.createElement("span");
    gem.className = "voice-gem";
    gem.setAttribute("aria-hidden", "true");
    const eq = document.createElement("span");
    eq.className = "voice-mini-eq";
    eq.setAttribute("aria-hidden", "true");
    eq.append(
      document.createElement("span"),
      document.createElement("span"),
      document.createElement("span"),
    );
    top.append(gem, eq);

    const name = document.createElement("span");
    name.className = "voice-card-name";
    name.textContent = voice.name;

    const trait = document.createElement("span");
    trait.className = "voice-card-trait";
    trait.textContent = voice.trait.replace("Default · ", "");

    btn.append(top, name, trait);
    btn.addEventListener("click", () => selectVoice(voice));
    btn.addEventListener("keydown", (e) => {
      let nextIdx: number | null = null;
      if (e.key === "ArrowRight") nextIdx = (idx + 1) % VOICE_PRESETS.length;
      else if (e.key === "ArrowLeft") nextIdx = (idx - 1 + VOICE_PRESETS.length) % VOICE_PRESETS.length;
      else if (e.key === "ArrowDown") nextIdx = (idx + 4) % VOICE_PRESETS.length;
      else if (e.key === "ArrowUp") nextIdx = (idx - 4 + VOICE_PRESETS.length) % VOICE_PRESETS.length;
      if (nextIdx !== null) {
        e.preventDefault();
        selectVoice(VOICE_PRESETS[nextIdx], true);
      }
    });
    voiceButtons.set(voice.name, btn);
    return btn;
  });
  voiceGrid.replaceChildren(...cards);
}

function renderSummary(): void {
  const perms = latestSnap?.permissions;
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

  const voiceTile = document.createElement("div");
  voiceTile.className = "sum-tile span-2";
  const vLabel = document.createElement("span");
  vLabel.textContent = "Gem’s Voice";
  const vBadge = document.createElement("span");
  vBadge.className = "sum-voice-badge";
  const vDot = document.createElement("span");
  vDot.className = "sum-voice-dot";
  vDot.style.background = `linear-gradient(135deg, ${selectedVoice.colorA}, ${selectedVoice.colorB})`;
  vBadge.append(vDot, document.createTextNode(`${selectedVoice.name} · ${selectedVoice.trait.replace("Default · ", "")}`));
  voiceTile.append(vLabel, vBadge);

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
    voiceTile,
  );

  const allGood = items.every(([, ok]) => ok);
  if (!keyStatus.configured) {
    readyHeadline.textContent = "Add your Gemini API key on Step 1 to connect.";
  } else if (allGood) {
    readyHeadline.textContent = "You’re ready to dive in.";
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
  const doneFlags = [keyStatus.configured, permsDone, Boolean(appSettings?.voiceName), keyStatus.configured && permsDone];

  stepDots.forEach((dot, i) => {
    if (i === currentStep) {
      dot.setAttribute("aria-current", "step");
    } else {
      dot.removeAttribute("aria-current");
    }
    dot.classList.toggle("done", i !== currentStep && doneFlags[i]);
  });

  backBtn.hidden = currentStep === 0;
  skipBtn.hidden = currentStep === LAST_STEP;
  testLiveBtn.hidden = currentStep !== LAST_STEP || !keyStatus.configured;
  nextBtn.textContent =
    currentStep === LAST_STEP
      ? "Start using GemDive →"
      : currentStep === 0
        ? "Continue to permissions →"
        : currentStep === 1
          ? "Pick Gem’s voice →"
          : "Continue →";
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
  currentStep = Math.max(0, Math.min(LAST_STEP, step));
  if (currentStep !== 2 && previewingVoice) stopVoicePreview();
  wizard.classList.toggle("voice-tinted", currentStep === 2);
  panels.forEach((p, i) => {
    const active = i === currentStep;
    p.hidden = !active;
    if (active) {
      p.classList.remove("entering");
      void p.offsetWidth;
      p.classList.add("entering");
    }
  });

  stopPermPolling();
  if (currentStep === 1 && !document.hidden) {
    startPermPolling();
  } else if (currentStep === 2) {
    renderVoiceStage();
    updateVoicePreviewAvailability();
  } else if (currentStep === LAST_STEP) {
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
  if (currentStep < LAST_STEP) {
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

// Step 3 voice showcase handlers
previewVoiceBtn.addEventListener("click", async () => {
  if (previewingVoice) {
    stopVoicePreview();
    return;
  }
  if (appSettings && (!appSettings.voiceEnabled || appSettings.voiceVolume <= 0)) {
    setFeedback(
      voiceFeedback,
      "warn",
      "Enable voice replies and raise the volume in Settings → Voice & AI.",
    );
    return;
  }
  const voiceName = selectedVoice.name;
  const seq = ++previewSeq;
  previewingVoice = true;
  voiceStage.classList.add("playing");
  setFeedback(voiceFeedback, null);
  updateVoicePreviewAvailability();
  void persistSelectedVoice(voiceName);

  const volume = Math.max(0, Math.min(1, appSettings?.voiceVolume ?? 1));
  try {
    const buffer = await loadPreviewBuffer(voiceName);
    if (seq !== previewSeq) return;
    const ctx = previewAudioCtx ?? new AudioContext();
    previewAudioCtx = ctx;
    if (ctx.state === "suspended") {
      await ctx.resume();
    }
    if (seq !== previewSeq) return;
    const source = ctx.createBufferSource();
    const gain = ctx.createGain();
    gain.gain.value = volume;
    source.buffer = buffer;
    source.connect(gain);
    gain.connect(ctx.destination);
    previewSource = source;
    source.onended = () => {
      source.disconnect();
      gain.disconnect();
      if (seq !== previewSeq) return;
      previewSource = null;
      previewingVoice = false;
      voiceStage.classList.remove("playing");
      updateVoicePreviewAvailability();
      setFeedback(
        voiceFeedback,
        "ok",
        `${voiceName} said hello. Pick another to compare or click Continue.`,
      );
    };
    source.start(0);
  } catch (localErr) {
    if (seq !== previewSeq) return;
    if (!keyStatus.configured) {
      previewingVoice = false;
      voiceStage.classList.remove("playing");
      updateVoicePreviewAvailability();
      setFeedback(voiceFeedback, "err", `Voice preview failed: ${String(localErr)}`);
      return;
    }
    // Fallback to live greeting only if the bundled clip is unavailable.
    previewVoiceBtn.disabled = true;
    previewVoiceSpinner.hidden = false;
    previewVoiceLabel.textContent = "Playing…";
    try {
      await persistSelectedVoice(voiceName);
      await bridge.testLiveVoice();
      if (seq !== previewSeq) return;
      setFeedback(
        voiceFeedback,
        "ok",
        `${voiceName} said hello. Pick another to compare or click Continue.`,
      );
    } catch (err) {
      if (seq !== previewSeq) return;
      setFeedback(voiceFeedback, "err", `Voice preview failed: ${String(err)}`);
    } finally {
      if (seq === previewSeq) {
        previewingVoice = false;
        voiceStage.classList.remove("playing");
        updateVoicePreviewAvailability();
      }
    }
  }
});

shuffleVoiceBtn.addEventListener("click", () => {
  const pool = VOICE_PRESETS.filter((v) => v.name !== selectedVoice.name);
  const pick = pool[Math.floor(Math.random() * pool.length)] ?? VOICE_PRESETS[0];
  selectVoice(pick);
  voiceButtons.get(pick.name)?.scrollIntoView({ block: "nearest", behavior: "smooth" });
});

// Step 4 quick Live test
testLiveBtn.addEventListener("click", async () => {
  testLiveBtn.disabled = true;
  testLiveBtn.textContent = "Testing…";
  setFeedback(readyFeedback, null);
  try {
    await bridge.testLiveVoice();
    setFeedback(
      readyFeedback,
      "ok",
      "Gem said hello. If you didn’t hear it, check your Mac’s audio output.",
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
    if (previewingVoice) stopVoicePreview();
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
  buildVoiceGrid();
  const [, settings] = await Promise.all([
    refreshKey(),
    bridge.getSettings().catch(() => null),
  ]);
  if (settings) {
    appSettings = settings;
    selectedVoice = findVoice(settings.voiceName);
  }
  renderVoiceStage();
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
