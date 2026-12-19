/// <reference types="vite/client" />

export type Mode = "talk" | "watch" | "do";
export type TaskPhase =
  | "idle"
  | "draft"
  | "clarify"
  | "ready"
  | "running"
  | "paused"
  | "stopped"
  | "verified";

export type OverlayVisualState =
  | "idle"
  | "listening"
  | "watching"
  | "preview"
  | "typing"
  | "paused";

export type PillTone = "cobalt" | "glacier" | "paused";
export type EngineStatus = "ready" | "active" | "standby" | "linked" | "offline";
export type EffectKind = "read" | "navigate" | "edit" | "send" | "confirm" | "pay" | "delete";
export type ApprovalChannel = "click" | "key" | "voice";

export interface Point {
  x: number;
  y: number;
}

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface ElementMarker {
  id: number;
  label: string;
  rect: Rect;
}

export interface OverlayState {
  visual: OverlayVisualState;
  cursorVisible: boolean;
  x: number;
  y: number;
  originX?: number;
  originY?: number;
  pill: string | null;
  pillTone: PillTone;
  targetRing: Rect | null;
  typingCaret: Point | null;
  elementMarkers?: ElementMarker[];
}

export interface EngineCard {
  id: string;
  name: string;
  status: EngineStatus;
  detail: string;
}

export interface PermissionsState {
  accessibility: boolean;
  screenRecording: boolean;
  microphone: boolean;
}

export interface Proposal {
  taskId: string;
  revision: number;
  epoch: number;
  stepId: string;
  observationId: string;
  label: string;
  target: Rect | null;
  effect: EffectKind;
  expectedResult: string;
}

export interface ConsentRequest {
  id: string;
  proposal: Proposal;
  targetContext: string;
  summary: string;
  expiresAtMs: number;
  voiceAllowed: boolean;
  cropDataUrl?: string | null;
}

export interface TaskBrief {
  taskId: string;
  revision: number;
  goal: string;
  allowedApps: string[];
  prohibited: string[];
  successCheck: string;
}

export interface TaskSnapshot {
  mode: Mode;
  phase: TaskPhase;
  standby: boolean;
  epoch: number;
  revision: number;
  gateOpen: boolean;
  statusTitle: string;
  statusSubtitle: string;
  lastInterrupt: string | null;
  overlay: OverlayState;
  pendingConsent: ConsentRequest | null;
  permissions: PermissionsState;
  engines: EngineCard[];
  completedSteps: number;
  queuedSteps?: number;
  devMode: boolean;
  activeBrief: TaskBrief | null;
  sessionApproved: boolean;
  transcript: string | null;
  liveConnected: boolean;
  liveConnecting: boolean;
  liveModel: string | null;
  liveError: string | null;
  apiKeyConfigured: boolean;
  acpRunning: boolean;
  acpStatusText: string | null;
}

export interface ApiKeyStatus {
  configured: boolean;
  source: "env" | "keychain" | null;
  maskedHint: string | null;
}

export interface VerifyKeyResult {
  ok: boolean;
  modelsFound: number;
  message: string;
  isNetworkError: boolean;
}

export type HotkeyMode = "toggle" | "hold" | "push";
export type LiveModelId = "duplex-1" | "live-1" | "decision-2";

export interface AppSettings {
  hotkeyMode: HotkeyMode;
  hotkeyShortcut: string;
  autoHideDock: boolean;
  autoHideDelayMs: number;
  allowScreenshots: boolean;
  persistTelemetry: boolean;
  voiceEnabled: boolean;
  voiceVolume: number;
  voiceName: string;
  voiceLanguage: string;
  thinkingLevel: "minimal" | "low" | "medium" | "high";
  greetOnConnect: boolean;
  localPlanner: string;
  systemPromptExtra: string;
  defaultModel: LiveModelId;
}

export interface TelemetryEvent {
  id: number;
  timestampMs: number;
  category: string;
  label: string;
  durationMs: number | null;
  ok: boolean;
  detail: string | null;
}

export interface CategoryStats {
  category: string;
  count: number;
  errors: number;
  lastMs: number | null;
  avgMs: number | null;
  p50Ms: number | null;
  p95Ms: number | null;
}

export interface TelemetrySnapshot {
  stats: CategoryStats[];
  events: TelemetryEvent[];
}

export interface SessionMarker {
  sessionId: string;
  version: string;
  startedAtMs: number;
  pid: number;
}

export interface IpsReportSummary {
  fileName: string;
  path: string;
  timestamp: string | null;
  appVersion: string | null;
  exceptionType: string | null;
  signal: string | null;
  faultingThread: number | null;
  faultingThreadName?: string | null;
  faultingFrames?: string[];
  terminationReason: string | null;
  modifiedMs: number;
}

export interface DiagnosticsStatus {
  logDir: string;
  telemetryPath: string;
  crashLogPath: string;
  previousCrashDetected: boolean;
  previousSession: SessionMarker | null;
  crashLogTail: string | null;
  recentIpsReports: IpsReportSummary[];
  persistTelemetry: boolean;
}

export interface DiagnosticsExportResult {
  path: string;
  eventCount: number;
  crashLogPresent: boolean;
  ipsReportsFound: number;
  previousSessionCrashed: boolean;
}

export interface UpdateInfo {
  version: string;
  currentVersion: string;
  date: string | null;
  notes: string;
}

export interface UpdateProgress {
  downloaded: number;
  total: number | null;
  done: boolean;
}

export interface McpServerSummary {
  name: string;
  transport: string;
  toolCount: number;
  tools: string[];
}

export interface MemoryEntry {
  key: string;
  value: string;
  tags: string[];
  updatedAtMs: number;
}

export interface SavedSkill {
  name: string;
  description: string;
  params: string[];
  steps: Array<{
    actionType: string;
    label: string;
    expectedResult: string;
    effect: EffectKind;
    args: Record<string, unknown>;
  }>;
  updatedAtMs: number;
}
