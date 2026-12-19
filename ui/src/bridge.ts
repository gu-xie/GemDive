import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  ApiKeyStatus,
  ApprovalChannel,
  AppSettings,
  DiagnosticsExportResult,
  DiagnosticsStatus,
  LiveModelId,
  McpServerSummary,
  MemoryEntry,
  Mode,
  OverlayVisualState,
  SavedSkill,
  TaskSnapshot,
  TelemetrySnapshot,
  UpdateInfo,
  VerifyKeyResult,
} from "./types";

const SNAPSHOT_EVENT = "gemdive://snapshot";

export const bridge = {
  getSnapshot: () => invoke<TaskSnapshot>("get_snapshot"),
  setMode: (mode: Mode) => invoke<void>("set_mode", { mode }),
  toggleStandby: () => invoke<void>("toggle_standby"),
  pauseRun: () => invoke<void>("pause_run"),
  stopRun: () => invoke<void>("stop_run"),
  approveBrief: (revision: number, session = false) => invoke<void>("approve_brief", { revision, session }),
  setDockSize: (width: number, height: number) => invoke<void>("set_dock_size", { width, height }),
  setTrayHeight: (height: number) => invoke<void>("set_tray_height", { height }),
  overlayCaptureRect: () =>
    invoke<[number, number, number, number] | null>("overlay_capture_rect"),
  resumeRun: () => invoke<void>("resume_run"),
  decideConsent: (requestId: string, approved: boolean, channel: ApprovalChannel) =>
    invoke<void>("decide_consent", { requestId, approved, channel }),
  refreshPermissions: () => invoke<void>("refresh_permissions"),
  requestAccessibility: () => invoke<boolean>("request_accessibility"),
  requestScreenRecording: () => invoke<boolean>("request_screen_recording"),
  requestMicrophone: () => invoke<boolean>("request_microphone"),
  openPrivacySettings: (pane: "accessibility" | "screen" | "microphone") =>
    invoke<void>("open_privacy_settings", { pane }),
  showPermissionHelper: (pane: "accessibility" | "screen") =>
    invoke<void>("show_permission_helper", { pane }),
  hidePermissionHelper: () => invoke<void>("hide_permission_helper"),
  startAppDrag: () => invoke<void>("start_app_drag"),
  revealAppInFinder: () => invoke<void>("reveal_app_in_finder"),
  openExternalUrl: (url: string) => invoke<void>("open_external_url", { url }),
  openOnboarding: () => invoke<void>("open_onboarding"),
  hideOnboarding: () => invoke<void>("hide_onboarding"),
  openSettings: (tab?: "general" | "voice" | "tools" | "telemetry") =>
    invoke<void>("open_settings", { tab }),
  getSettings: () => invoke<AppSettings>("get_settings"),
  updateSettings: (settings: AppSettings) => invoke<AppSettings>("update_settings", { settings }),
  getHotkeyStatus: () => invoke<string>("get_hotkey_status"),
  testLiveVoice: () => invoke<void>("test_live_voice"),
  testAudioOutput: () => invoke<string>("test_audio_output"),
  getTelemetry: () => invoke<TelemetrySnapshot>("get_telemetry"),
  clearTelemetry: () => invoke<void>("clear_telemetry"),
  getDiagnosticsStatus: () => invoke<DiagnosticsStatus>("get_diagnostics_status"),
  exportDiagnosticsBundle: () => invoke<DiagnosticsExportResult>("export_diagnostics_bundle"),
  revealDiagnosticsFolder: () => invoke<void>("reveal_diagnostics_folder"),
  setDockPinned: (pinned: boolean) => invoke<void>("set_dock_pinned", { pinned }),
  dismissDock: () => invoke<void>("dismiss_dock"),
  getAppVersion: () => invoke<string>("get_app_version"),
  getPendingUpdate: () => invoke<UpdateInfo | null>("get_pending_update"),
  checkForUpdate: () => invoke<UpdateInfo | null>("check_for_update"),
  installUpdate: () => invoke<void>("install_update"),
  quitApp: () => invoke<void>("quit_app"),
  connectLive: (model?: LiveModelId) =>
    invoke<string>("connect_live", { model }),
  disconnectLive: () => invoke<void>("disconnect_live"),
  sendTypedTurn: (text: string) => invoke<void>("send_typed_turn", { text }),
  runLocalCommand: (text: string) => invoke<boolean>("run_local_command", { text }),
  getUsageTotals: () =>
    invoke<{ duplexSeconds: number; inputTokens: number; outputTokens: number }>(
      "get_usage_totals",
    ),
  clearMemory: () => invoke<void>("clear_memory"),
  hasApiKey: () => invoke<boolean>("has_api_key"),
  apiKeyStatus: () => invoke<ApiKeyStatus>("api_key_status"),
  verifyApiKey: (key?: string) => invoke<VerifyKeyResult>("verify_api_key", { key }),
  saveApiKey: (key: string) => invoke<ApiKeyStatus>("save_api_key", { key }),
  deleteApiKey: () => invoke<void>("delete_api_key"),
  selectTargetWithDecision2: (goal: string) =>
    invoke<string>("select_target_with_decision2", { goal }),
  ocrScreenRegion: (region?: { x: number; y: number; width: number; height: number }) =>
    invoke<string[]>("ocr_screen_region", { region }),
  escalateHydrogen: (goal: string, context?: string) =>
    invoke<{submitted: number; acknowledged: number; failed: number}>("escalate_hydrogen", { goal, context }),
  acpStatus: () => invoke<boolean>("acp_status"),
  listMcpServers: () => invoke<McpServerSummary[]>("list_mcp_servers"),
  reloadMcpServers: () => invoke<McpServerSummary[]>("reload_mcp_servers"),
  listSkills: () => invoke<SavedSkill[]>("list_skills"),
  deleteSkill: (name: string) => invoke<boolean>("delete_skill", { name }),
  listMemories: () => invoke<MemoryEntry[]>("list_memories"),
  deleteMemory: (key: string) => invoke<boolean>("delete_memory", { key }),
  delegateCodingTask: (workspace: string, prompt: string) =>
    invoke("delegate_coding_task", { workspace, prompt }),
  cancelCodingTask: () => invoke<void>("cancel_coding_task"),
  // Dev-only commands (rejected by Rust when dev_mode == false).
  devSetOverlayState: (targetState: OverlayVisualState) =>
    invoke<void>("dev_set_overlay_state", { targetState }),
  devTriggerConsentDemo: (kind: "send" | "pay") =>
    invoke<void>("dev_trigger_consent_demo", { kind }),
  devInputProofOfLife: () => invoke<string>("dev_input_proof_of_life"),
};

export async function subscribeSnapshot(
  onSnapshot: (snap: TaskSnapshot) => void,
): Promise<() => void> {
  const unlisten = await listen<TaskSnapshot>(SNAPSHOT_EVENT, (event) => {
    onSnapshot(event.payload);
  });
  const initial = await bridge.getSnapshot();
  onSnapshot(initial);
  return unlisten;
}
