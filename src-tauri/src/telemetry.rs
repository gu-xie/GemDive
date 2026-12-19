//! Response-time and event telemetry ring buffer with optional disk-backed
//! flight recorder (`telemetry.jsonl`), unclean-exit crash detection, panic
//! tail capture, macOS `DiagnosticReports/*.ips` inspection, and scrubbed
//! diagnostics bundle export.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MAX_EVENTS: usize = 150;
const MAX_LOG_BYTES: u64 = 512 * 1024;
const MAX_EXPORT_EVENTS: usize = 500;
const MAX_CRASH_LOG_TAIL_BYTES: usize = 16 * 1024;
const MAX_IPS_READ_BYTES: u64 = 2 * 1024 * 1024;
const MAX_IPS_REPORTS: usize = 5;
const MAX_IPS_FRAMES: usize = 30;

const TELEMETRY_FILE: &str = "telemetry.jsonl";
const TELEMETRY_PREV_FILE: &str = "telemetry.prev.jsonl";
const ACTIVE_SESSION_FILE: &str = "active-session.json";
const CRASH_LOG_FILE: &str = "crash.log";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn scrub_text(text: &str) -> String {
    if gemdive_core::contains_secret_material(text) {
        "[redacted]".to_string()
    } else {
        text.to_string()
    }
}

pub(crate) fn scrub_multiline(text: &str) -> String {
    text.lines()
        .map(scrub_text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn redact_home_prefix(path: &Path) -> String {
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            if let Ok(rel) = path.strip_prefix(&home) {
                if rel.as_os_str().is_empty() {
                    return "~".to_string();
                }
                return format!("~/{}", rel.display());
            }
        }
    }
    path.display().to_string()
}

fn slice_utf8_window(s: &str, start: usize, max_bytes: usize) -> &str {
    let mut end = s.len().min(start.saturating_add(max_bytes));
    while end > start && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[start..end]
}

/// Rotates `path` to `prev_path` once it reaches `MAX_LOG_BYTES` (512 KiB).
pub(crate) fn rotate_file_if_large(path: &Path, prev_path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() >= MAX_LOG_BYTES {
            let _ = fs::remove_file(prev_path);
            let _ = fs::rename(path, prev_path);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryEvent {
    pub id: u64,
    pub timestamp_ms: u64,
    pub category: String,
    pub label: String,
    pub duration_ms: Option<u64>,
    pub ok: bool,
    pub detail: Option<String>,
}

impl TelemetryEvent {
    pub fn sanitized(&self) -> Self {
        Self {
            id: self.id,
            timestamp_ms: self.timestamp_ms,
            category: self.category.clone(),
            label: scrub_text(&self.label),
            duration_ms: self.duration_ms,
            ok: self.ok,
            detail: self.detail.as_deref().map(scrub_text),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryStats {
    pub category: String,
    pub count: usize,
    pub errors: usize,
    pub last_ms: Option<u64>,
    pub avg_ms: Option<u64>,
    pub p50_ms: Option<u64>,
    pub p95_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetrySnapshot {
    pub stats: Vec<CategoryStats>,
    pub events: Vec<TelemetryEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionMarker {
    pub session_id: String,
    pub version: String,
    pub started_at_ms: u64,
    pub pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IpsReportSummary {
    pub file_name: String,
    pub path: String,
    pub timestamp: Option<String>,
    pub app_version: Option<String>,
    pub exception_type: Option<String>,
    pub signal: Option<String>,
    pub faulting_thread: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faulting_thread_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub faulting_frames: Vec<String>,
    pub termination_reason: Option<String>,
    pub modified_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsStatus {
    pub log_dir: String,
    pub telemetry_path: String,
    pub crash_log_path: String,
    pub previous_crash_detected: bool,
    pub previous_session: Option<SessionMarker>,
    pub crash_log_tail: Option<String>,
    pub recent_ips_reports: Vec<IpsReportSummary>,
    pub persist_telemetry: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsExportResult {
    pub path: String,
    pub event_count: usize,
    pub crash_log_present: bool,
    pub ips_reports_found: usize,
    pub previous_session_crashed: bool,
}

struct DiskStorage {
    dir: PathBuf,
    write_lock: Mutex<()>,
    persist_enabled: AtomicBool,
    previous_crash: Option<SessionMarker>,
    session: SessionMarker,
}

#[derive(Default)]
pub struct TelemetryLog {
    next_id: AtomicU64,
    turn_started_ms: AtomicU64,
    first_audio_seen: AtomicBool,
    first_transcript_seen: AtomicBool,
    events: Mutex<VecDeque<TelemetryEvent>>,
    storage: Option<DiskStorage>,
}

impl TelemetryLog {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a disk-backed telemetry flight recorder inside `dir`.
    /// Loads recent events from prior sessions, detects unclean previous exits
    /// via `active-session.json`, and writes a fresh session marker.
    pub fn with_storage(dir: PathBuf, version: &str, persist_enabled: bool) -> Self {
        let _ = fs::create_dir_all(&dir);
        let marker_path = dir.join(ACTIVE_SESSION_FILE);
        let previous_crash = fs::read_to_string(&marker_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<SessionMarker>(&raw).ok());

        let loaded = load_events_from_dir(&dir, MAX_EVENTS);
        let max_loaded_id = loaded.iter().map(|e| e.id).max().unwrap_or(0);
        let mut ring = VecDeque::with_capacity(MAX_EVENTS);
        for ev in loaded {
            if ring.len() >= MAX_EVENTS {
                ring.pop_front();
            }
            ring.push_back(ev);
        }

        let started_at_ms = now_ms();
        let pid = std::process::id();
        let session = SessionMarker {
            session_id: format!("sess-{started_at_ms}-{pid}"),
            version: version.to_string(),
            started_at_ms,
            pid,
        };
        if let Ok(json) = serde_json::to_string_pretty(&session) {
            let _ = fs::write(&marker_path, json);
        }

        let log = Self {
            next_id: AtomicU64::new(max_loaded_id),
            turn_started_ms: AtomicU64::new(0),
            first_audio_seen: AtomicBool::new(false),
            first_transcript_seen: AtomicBool::new(false),
            events: Mutex::new(ring),
            storage: Some(DiskStorage {
                dir,
                write_lock: Mutex::new(()),
                persist_enabled: AtomicBool::new(persist_enabled),
                previous_crash: previous_crash.clone(),
                session,
            }),
        };

        if let Some(prev) = previous_crash {
            log.record(
                "crash",
                "Previous session ended unexpectedly",
                None,
                false,
                Some(format!(
                    "v{} pid={} started_at_ms={}",
                    prev.version, prev.pid, prev.started_at_ms
                )),
            );
        }

        log
    }

    pub fn log_dir(&self) -> Option<PathBuf> {
        self.storage.as_ref().map(|s| s.dir.clone())
    }

    pub fn persist_enabled(&self) -> bool {
        self.storage
            .as_ref()
            .is_some_and(|s| s.persist_enabled.load(Ordering::Acquire))
    }

    pub fn set_persist_enabled(&self, enabled: bool) {
        if let Some(storage) = &self.storage {
            storage.persist_enabled.store(enabled, Ordering::Release);
        }
    }

    #[cfg(test)]
    pub fn previous_crash_detected(&self) -> bool {
        self.storage
            .as_ref()
            .is_some_and(|s| s.previous_crash.is_some())
    }

    /// Removes the active-session marker on clean application shutdown so the
    /// next launch knows this session did not crash.
    pub fn mark_clean_exit(&self) {
        let Some(storage) = &self.storage else {
            return;
        };
        let _guard = storage.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = fs::remove_file(storage.dir.join(ACTIVE_SESSION_FILE));
    }

    /// Marks the start of a user turn or wake so `first_audio` and
    /// `first_transcript` latencies are measured from this timestamp.
    pub fn mark_turn_start(&self) {
        self.turn_started_ms.store(now_ms(), Ordering::Release);
        self.first_audio_seen.store(false, Ordering::Release);
        self.first_transcript_seen.store(false, Ordering::Release);
    }

    pub fn record_first_audio_if_pending(&self) -> Option<TelemetryEvent> {
        let start = self.turn_started_ms.load(Ordering::Acquire);
        if start == 0 {
            return None;
        }
        if self.first_audio_seen.swap(true, Ordering::AcqRel) {
            return None;
        }
        let elapsed = now_ms().saturating_sub(start);
        Some(self.record("first_audio", "First audio chunk", Some(elapsed), true, None))
    }

    pub fn record_first_transcript_if_pending(&self) -> Option<TelemetryEvent> {
        let start = self.turn_started_ms.load(Ordering::Acquire);
        if start == 0 {
            return None;
        }
        if self.first_transcript_seen.swap(true, Ordering::AcqRel) {
            return None;
        }
        let elapsed = now_ms().saturating_sub(start);
        Some(self.record(
            "first_transcript",
            "First model transcript",
            Some(elapsed),
            true,
            None,
        ))
    }

    pub fn record(
        &self,
        category: impl Into<String>,
        label: impl Into<String>,
        duration_ms: Option<u64>,
        ok: bool,
        detail: Option<String>,
    ) -> TelemetryEvent {
        let ev = TelemetryEvent {
            id: self.next_id.fetch_add(1, Ordering::Relaxed) + 1,
            timestamp_ms: now_ms(),
            category: category.into(),
            label: label.into(),
            duration_ms,
            ok,
            detail,
        };
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_EVENTS {
            guard.pop_front();
        }
        guard.push_back(ev.clone());
        drop(guard);
        self.append_event_to_disk(&ev);
        ev
    }

    /// Returns the most recent `limit` sanitized events in chronological order
    /// for panic flight-recorder dumps.
    pub fn recent_sanitized(&self, limit: usize) -> Vec<TelemetryEvent> {
        let guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        let skip = guard.len().saturating_sub(limit);
        guard
            .iter()
            .skip(skip)
            .map(TelemetryEvent::sanitized)
            .collect()
    }

    /// Panic-safe, non-blocking flight recorder capture for the global panic
    /// hook. Never blocks on `Mutex::lock()` (uses `try_lock()` and skips
    /// gracefully on `WouldBlock`) so a panic on a thread holding a telemetry
    /// mutex can never deadlock the crashing process.
    pub fn try_capture_panic_flight_recorder(&self, summary: &str, limit: usize) -> String {
        let ev = TelemetryEvent {
            id: self.next_id.fetch_add(1, Ordering::Relaxed) + 1,
            timestamp_ms: now_ms(),
            category: "crash".into(),
            label: "Rust panic captured".into(),
            duration_ms: None,
            ok: false,
            detail: Some(scrub_text(summary)),
        };

        let events: Option<Vec<TelemetryEvent>> = match self.events.try_lock() {
            Ok(mut guard) => {
                if guard.len() >= MAX_EVENTS {
                    guard.pop_front();
                }
                guard.push_back(ev.clone());
                let skip = guard.len().saturating_sub(limit);
                Some(guard.iter().skip(skip).map(TelemetryEvent::sanitized).collect())
            }
            Err(std::sync::TryLockError::Poisoned(p)) => {
                let mut guard = p.into_inner();
                if guard.len() >= MAX_EVENTS {
                    guard.pop_front();
                }
                guard.push_back(ev.clone());
                let skip = guard.len().saturating_sub(limit);
                Some(guard.iter().skip(skip).map(TelemetryEvent::sanitized).collect())
            }
            Err(std::sync::TryLockError::WouldBlock) => None,
        };

        // Best-effort non-blocking disk append to telemetry.jsonl.
        if let Some(storage) = &self.storage {
            if storage.persist_enabled.load(Ordering::Acquire) {
                let lock_res = match storage.write_lock.try_lock() {
                    Ok(g) => Some(g),
                    Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
                    Err(std::sync::TryLockError::WouldBlock) => None,
                };
                if let Some(_guard) = lock_res {
                    if let Ok(line) = serde_json::to_string(&ev.sanitized()) {
                        let path = storage.dir.join(TELEMETRY_FILE);
                        rotate_file_if_large(&path, &storage.dir.join(TELEMETRY_PREV_FILE));
                        if let Ok(mut file) =
                            OpenOptions::new().create(true).append(true).open(&path)
                        {
                            let _ = writeln!(file, "{line}");
                        }
                    }
                }
            }
        }

        let mut out = String::from("--- Recent Telemetry Flight Recorder ---\n");
        match events {
            None => out.push_str("(telemetry buffer locked during panic)\n"),
            Some(list) if list.is_empty() => out.push_str("(no telemetry events recorded)\n"),
            Some(list) => {
                for ev in list {
                    let dur = ev
                        .duration_ms
                        .map(|d| format!("{d}ms"))
                        .unwrap_or_else(|| "-".into());
                    let status = if ev.ok { "ok" } else { "ERR" };
                    let det = ev
                        .detail
                        .as_deref()
                        .map(|d| format!(" | {d}"))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "[{}] #{} {} [{}] ({}) {}{}\n",
                        ev.timestamp_ms, ev.id, ev.category, status, dur, ev.label, det
                    ));
                }
            }
        }
        out
    }

    fn append_event_to_disk(&self, ev: &TelemetryEvent) {
        let Some(storage) = &self.storage else {
            return;
        };
        if !storage.persist_enabled.load(Ordering::Acquire) {
            return;
        }
        let sanitized = ev.sanitized();
        let Ok(line) = serde_json::to_string(&sanitized) else {
            return;
        };
        let _guard = storage.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = storage.dir.join(TELEMETRY_FILE);
        rotate_file_if_large(&path, &storage.dir.join(TELEMETRY_PREV_FILE));
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(file, "{line}");
        }
    }

    pub fn clear(&self) {
        self.turn_started_ms.store(0, Ordering::Release);
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        if let Some(storage) = &self.storage {
            let _guard = storage.write_lock.lock().unwrap_or_else(|e| e.into_inner());
            let _ = fs::remove_file(storage.dir.join(TELEMETRY_FILE));
            let _ = fs::remove_file(storage.dir.join(TELEMETRY_PREV_FILE));
        }
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        let guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        let events: Vec<TelemetryEvent> = guard.iter().rev().cloned().collect();

        let mut grouped: BTreeMap<String, (usize, usize, Option<u64>, Vec<u64>)> = BTreeMap::new();
        for ev in guard.iter() {
            let entry = grouped
                .entry(ev.category.clone())
                .or_insert_with(|| (0, 0, None, Vec::new()));
            entry.0 += 1;
            if !ev.ok {
                entry.1 += 1;
            }
            if let Some(d) = ev.duration_ms {
                entry.2 = Some(d);
                entry.3.push(d);
            }
        }

        let stats = grouped
            .into_iter()
            .map(|(category, (count, errors, last_ms, mut durs))| {
                durs.sort_unstable();
                let avg_ms = if durs.is_empty() {
                    None
                } else {
                    Some(durs.iter().sum::<u64>() / durs.len() as u64)
                };
                let p50_ms = percentile(&durs, 0.50);
                let p95_ms = percentile(&durs, 0.95);
                CategoryStats {
                    category,
                    count,
                    errors,
                    last_ms,
                    avg_ms,
                    p50_ms,
                    p95_ms,
                }
            })
            .collect();

        TelemetrySnapshot { stats, events }
    }

    pub fn diagnostics_status(&self) -> DiagnosticsStatus {
        self.diagnostics_status_with_ips_dirs(&default_ips_dirs())
    }

    pub fn diagnostics_status_with_ips_dirs(&self, ips_dirs: &[PathBuf]) -> DiagnosticsStatus {
        let dir = self
            .storage
            .as_ref()
            .map(|s| s.dir.clone())
            .unwrap_or_else(default_app_log_dir);
        let telemetry_path = dir.join(TELEMETRY_FILE);
        let crash_log_path = dir.join(CRASH_LOG_FILE);
        let crash_log_tail = read_file_tail_scrubbed(&crash_log_path, MAX_CRASH_LOG_TAIL_BYTES);
        let recent_ips_reports = scan_ips_reports_in_dirs(ips_dirs, MAX_IPS_REPORTS);
        let previous_session = self
            .storage
            .as_ref()
            .and_then(|s| s.previous_crash.clone());
        DiagnosticsStatus {
            log_dir: dir.display().to_string(),
            telemetry_path: telemetry_path.display().to_string(),
            crash_log_path: crash_log_path.display().to_string(),
            previous_crash_detected: previous_session.is_some(),
            previous_session,
            crash_log_tail,
            recent_ips_reports,
            persist_telemetry: self.persist_enabled(),
        }
    }

    pub fn export_diagnostics_bundle(&self, version: &str) -> Result<DiagnosticsExportResult, String> {
        self.export_diagnostics_bundle_with_ips_dirs(version, &default_ips_dirs())
    }

    pub fn export_diagnostics_bundle_with_ips_dirs(
        &self,
        version: &str,
        ips_dirs: &[PathBuf],
    ) -> Result<DiagnosticsExportResult, String> {
        let dir = self
            .storage
            .as_ref()
            .map(|s| s.dir.clone())
            .unwrap_or_else(default_app_log_dir);
        let exports_dir = dir.join("exports");
        fs::create_dir_all(&exports_dir)
            .map_err(|e| format!("Failed to create diagnostics export folder: {e}"))?;

        let disk_events = load_events_from_dir(&dir, MAX_EXPORT_EVENTS);
        let mem_events = self.recent_sanitized(MAX_EXPORT_EVENTS);
        // Merge disk history with live in-memory events (crucial when
        // persist_telemetry is toggled off so current-session events are never lost).
        let mut merged: Vec<TelemetryEvent> = Vec::new();
        let mut seen_ids = std::collections::HashSet::new();
        for ev in disk_events.into_iter().map(|e| e.sanitized()) {
            if seen_ids.insert((ev.id, ev.timestamp_ms)) {
                merged.push(ev);
            }
        }
        for ev in mem_events {
            if seen_ids.insert((ev.id, ev.timestamp_ms)) {
                merged.push(ev);
            }
        }
        if merged.len() > MAX_EXPORT_EVENTS {
            let drain = merged.len() - MAX_EXPORT_EVENTS;
            merged.drain(0..drain);
        }
        let events = merged;

        let crash_log_tail = read_file_tail_scrubbed(&dir.join(CRASH_LOG_FILE), MAX_CRASH_LOG_TAIL_BYTES);
        let recent_ips = scan_ips_reports_in_dirs(ips_dirs, MAX_IPS_REPORTS);
        let previous_session = self
            .storage
            .as_ref()
            .and_then(|s| s.previous_crash.clone());
        let current_session = self.storage.as_ref().map(|s| s.session.clone());
        let exported_at_ms = now_ms();

        let bundle = serde_json::json!({
            "schemaVersion": 1,
            "exportedAtMs": exported_at_ms,
            "appVersion": version,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "currentSession": current_session,
            "previousCrashDetected": previous_session.is_some(),
            "previousSession": previous_session,
            "telemetryEventCount": events.len(),
            "stats": self.snapshot().stats,
            "events": events,
            "crashLogTail": crash_log_tail,
            "recentIpsReports": recent_ips,
        });

        let out_path = exports_dir.join(format!("gemdive-diagnostics-{exported_at_ms}.json"));
        let serialized = serde_json::to_string_pretty(&bundle)
            .map_err(|e| format!("Failed to serialize diagnostics bundle: {e}"))?;
        fs::write(&out_path, serialized)
            .map_err(|e| format!("Failed to write diagnostics bundle: {e}"))?;

        Ok(DiagnosticsExportResult {
            path: out_path.display().to_string(),
            event_count: events.len(),
            crash_log_present: crash_log_tail.is_some(),
            ips_reports_found: recent_ips.len(),
            previous_session_crashed: previous_session.is_some(),
        })
    }
}

pub fn default_app_log_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join("Library/Application Support/com.guxie.gemdive")
    } else {
        std::env::temp_dir().join("gemdive-logs")
    }
}

fn default_ips_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join("Library/Logs/DiagnosticReports"));
    }
    dirs.push(PathBuf::from("/Library/Logs/DiagnosticReports"));
    dirs
}

fn load_events_from_dir(dir: &Path, max_events: usize) -> Vec<TelemetryEvent> {
    let mut ring = VecDeque::with_capacity(max_events.min(512));
    for name in [TELEMETRY_PREV_FILE, TELEMETRY_FILE] {
        let path = dir.join(name);
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(ev) = serde_json::from_str::<TelemetryEvent>(trimmed) {
                if ring.len() >= max_events {
                    ring.pop_front();
                }
                ring.push_back(ev);
            }
        }
    }
    ring.into_iter().collect()
}

fn read_file_tail_scrubbed(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    let len = meta.len() as usize;
    if len == 0 {
        return None;
    }
    let mut buf = Vec::new();
    if len > max_bytes {
        use std::io::{Seek, SeekFrom};
        let _ = file.seek(SeekFrom::End(-(max_bytes as i64)));
    }
    file.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let trimmed = if len > max_bytes {
        text.find('\n').map_or(text.as_ref(), |idx| &text[idx + 1..])
    } else {
        text.as_ref()
    };
    let scrubbed = scrub_multiline(trimmed.trim());
    if scrubbed.is_empty() {
        None
    } else {
        Some(scrubbed)
    }
}

pub fn scan_ips_reports_in_dirs(dirs: &[PathBuf], max_reports: usize) -> Vec<IpsReportSummary> {
    let mut found: Vec<IpsReportSummary> = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = file_name.to_ascii_lowercase();
            if !lower.contains("gemdive") || !(lower.ends_with(".ips") || lower.ends_with(".crash"))
            {
                continue;
            }
            let modified_ms = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as u64);
            found.push(parse_ips_report(&path, file_name, modified_ms));
        }
    }
    found.sort_by_key(|a| std::cmp::Reverse(a.modified_ms));
    found.truncate(max_reports);
    found
}

fn extract_json_str_field(haystack: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = haystack.find(&needle)?;
    let rest = &haystack[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }
    let inner = &after_colon[1..];
    let mut out = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn extract_json_usize_field(haystack: &str, key: &str) -> Option<usize> {
    let needle = format!("\"{key}\"");
    let pos = haystack.find(&needle)?;
    let rest = &haystack[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let digits: String = after_colon
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<usize>().ok()
}

fn parse_ips_report(path: &Path, file_name: &str, modified_ms: u64) -> IpsReportSummary {
    let mut summary = IpsReportSummary {
        file_name: file_name.to_string(),
        path: redact_home_prefix(path),
        timestamp: None,
        app_version: None,
        exception_type: None,
        signal: None,
        faulting_thread: None,
        faulting_thread_name: None,
        faulting_frames: Vec::new(),
        termination_reason: None,
        modified_ms,
    };
    let Ok(mut file) = File::open(path) else {
        return summary;
    };
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut content = String::new();
    let mut tail_snippet = String::new();
    if file_len <= MAX_IPS_READ_BYTES {
        let _ = file.read_to_string(&mut content);
    } else {
        // Large macOS .ips reports (>256 KiB) often place exception/termination
        // metadata at the head or tail. Read bounded 128 KiB head + 128 KiB tail.
        let half = MAX_IPS_READ_BYTES / 2;
        let mut head_buf = Vec::new();
        let _ = (&mut file).take(half).read_to_end(&mut head_buf);
        content = String::from_utf8_lossy(&head_buf).into_owned();
        use std::io::{Seek, SeekFrom};
        if file.seek(SeekFrom::End(-(half as i64))).is_ok() {
            let mut tail_buf = Vec::new();
            let _ = file.take(half).read_to_end(&mut tail_buf);
            tail_snippet = String::from_utf8_lossy(&tail_buf).into_owned();
        }
    }

    let mut lines = content.splitn(2, '\n');
    let first_line = lines.next().unwrap_or_default().trim();
    let rest = lines.next().unwrap_or_default().trim();

    if let Ok(header) = serde_json::from_str::<serde_json::Value>(first_line) {
        summary.timestamp = header
            .get("timestamp")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        summary.app_version = header
            .get("app_version")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
    }

    if let Ok(payload) = serde_json::from_str::<serde_json::Value>(rest) {
        if let Some(exc) = payload.get("exception") {
            summary.exception_type = exc
                .get("type")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            summary.signal = exc
                .get("signal")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
        }
        summary.faulting_thread = payload
            .get("faultingThread")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        if let Some(ft_idx) = summary.faulting_thread {
            if let Some(thread) = payload
                .get("threads")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.get(ft_idx))
            {
                summary.faulting_thread_name = thread
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(scrub_text);
                let images: Vec<&str> = payload
                    .get("usedImages")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .map(|img| img.get("name").and_then(|n| n.as_str()).unwrap_or("?"))
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(frames) = thread.get("frames").and_then(|v| v.as_array()) {
                    summary.faulting_frames = frames
                        .iter()
                        .take(MAX_IPS_FRAMES)
                        .enumerate()
                        .map(|(idx, f)| {
                            let img = f
                                .get("imageIndex")
                                .and_then(|v| v.as_u64())
                                .and_then(|i| images.get(i as usize).copied())
                                .unwrap_or("?");
                            let sym = f
                                .get("symbol")
                                .and_then(|v| v.as_str())
                                .unwrap_or("<no symbol>");
                            let sym_loc = f
                                .get("symbolLocation")
                                .and_then(|v| v.as_u64())
                                .map(|n| format!(" +{n}"))
                                .unwrap_or_default();
                            let off = f
                                .get("imageOffset")
                                .and_then(|v| v.as_u64())
                                .map(|n| format!(" (off={n})"))
                                .unwrap_or_default();
                            scrub_text(&format!("#{idx:02} [{img}] {sym}{sym_loc}{off}"))
                        })
                        .collect();
                }
            }
        }
        if let Some(term) = payload.get("termination") {
            summary.termination_reason = term
                .get("indicator")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .or_else(|| {
                    term.get("reasons")
                        .and_then(|v| v.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string)
                });
        }
    } else {
        // Fallback for large (>256 KiB) truncated JSON .ips reports AND legacy .crash files.
        for chunk in [rest, tail_snippet.as_str()] {
            if chunk.is_empty() {
                continue;
            }
            if summary.faulting_thread.is_none() {
                summary.faulting_thread = extract_json_usize_field(chunk, "faultingThread");
            }
            if let Some(exc_pos) = chunk.find("\"exception\"") {
                let exc_slice = slice_utf8_window(chunk, exc_pos, 512);
                if summary.exception_type.is_none() {
                    summary.exception_type = extract_json_str_field(exc_slice, "type");
                }
                if summary.signal.is_none() {
                    summary.signal = extract_json_str_field(exc_slice, "signal");
                }
            }
            if let Some(term_pos) = chunk.find("\"termination\"") {
                let term_slice = slice_utf8_window(chunk, term_pos, 512);
                if summary.termination_reason.is_none() {
                    summary.termination_reason = extract_json_str_field(term_slice, "indicator");
                }
            }
        }
        for line in content.lines().take(64) {
            let trimmed = line.trim();
            if summary.exception_type.is_none() {
                if let Some(val) = trimmed.strip_prefix("Exception Type:") {
                    summary.exception_type = Some(val.trim().to_string());
                }
            }
            if summary.termination_reason.is_none() {
                if let Some(val) = trimmed.strip_prefix("Termination Reason:") {
                    summary.termination_reason = Some(val.trim().to_string());
                }
            }
        }
    }
    summary
}

fn percentile(sorted: &[u64], q: f64) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((sorted.len() as f64 - 1.0) * q).round() as usize;
    sorted.get(idx).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gemdive-tel-test-{label}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn transcript_timing_is_content_free_and_clear_ends_pending_turn() {
        let log = TelemetryLog::new();
        log.mark_turn_start();
        assert!(log
            .record_first_transcript_if_pending()
            .unwrap()
            .detail
            .is_none());
        log.clear();
        assert!(log.record_first_audio_if_pending().is_none());
        assert!(log.snapshot().events.is_empty());
    }

    #[test]
    fn computes_percentiles_and_ring_bound() {
        let log = TelemetryLog::new();
        for i in 1..=200u64 {
            log.record("live_connect", "connect", Some(i * 10), i % 10 != 0, None);
        }
        let snap = log.snapshot();
        assert_eq!(snap.events.len(), MAX_EVENTS);
        assert_eq!(snap.events[0].duration_ms, Some(2000));
        let st = snap
            .stats
            .iter()
            .find(|s| s.category == "live_connect")
            .unwrap();
        assert_eq!(st.count, MAX_EVENTS);
        assert_eq!(st.last_ms, Some(2000));
        assert!(st.p50_ms.unwrap() <= st.p95_ms.unwrap());
    }

    #[test]
    fn persists_scrubs_secrets_and_detects_unclean_crash_vs_clean_exit() {
        let dir = temp_dir("crash-detect");
        let log1 = TelemetryLog::with_storage(dir.clone(), "0.1.21", true);
        assert!(!log1.previous_crash_detected());
        log1.record(
            "dispatch",
            "Open Chrome",
            Some(42),
            true,
            Some("Authorization: Bearer super_secret_token_value_1234567890".into()),
        );
        log1.record("live_connect", "Connected Live 1", Some(120), true, None);

        // Verify disk file scrubbed the bearer token.
        let raw = fs::read_to_string(dir.join(TELEMETRY_FILE)).unwrap();
        assert!(!raw.contains("super_secret_token_value"));
        assert!(raw.contains("[redacted]"));
        assert!(raw.contains("Connected Live 1"));

        // Simulate crash (drop log1 WITHOUT calling mark_clean_exit).
        drop(log1);

        let log2 = TelemetryLog::with_storage(dir.clone(), "0.1.21", true);
        assert!(log2.previous_crash_detected());
        let snap = log2.snapshot();
        assert!(snap.events.iter().any(|e| e.category == "crash"));
        assert!(snap.events.iter().any(|e| e.label == "Connected Live 1"));

        // Now exit cleanly and verify next launch sees no crash.
        log2.mark_clean_exit();
        drop(log2);

        let log3 = TelemetryLog::with_storage(dir.clone(), "0.1.21", true);
        assert!(!log3.previous_crash_detected());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotates_jsonl_file_above_size_cap() {
        let dir = temp_dir("rotate");
        let log = TelemetryLog::with_storage(dir.clone(), "0.1.21", true);
        let big_detail = "x".repeat(4096);
        for i in 0..160 {
            log.record(
                "dispatch",
                format!("step-{i}"),
                Some(10),
                true,
                Some(big_detail.clone()),
            );
        }
        assert!(dir.join(TELEMETRY_PREV_FILE).exists());
        assert!(dir.join(TELEMETRY_FILE).exists());
        let current_len = fs::metadata(dir.join(TELEMETRY_FILE)).unwrap().len();
        assert!(current_len < MAX_LOG_BYTES + 8192);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_macos_ips_reports_and_exports_scrubbed_bundle() {
        let dir = temp_dir("export");
        let ips_dir = dir.join("DiagnosticReports");
        fs::create_dir_all(&ips_dir).unwrap();
        let ips_file = ips_dir.join("GemDive-2026-12-19-101500.ips");
        fs::write(
            &ips_file,
            r#"{"app_name":"GemDive","timestamp":"2026-12-19 10:15:00.00 -0600","app_version":"0.1.20"}
{"faultingThread":0,"exception":{"type":"EXC_BAD_ACCESS","signal":"SIGSEGV"},"termination":{"indicator":"Segmentation fault: 11"},"usedImages":[{"name":"gemdive"}],"threads":[{"name":"tokio-rt-worker","frames":[{"imageIndex":0,"symbol":"gd_focus","symbolLocation":64,"imageOffset":9634072}]}]}"#,
        )
        .unwrap();
        fs::write(
            dir.join(CRASH_LOG_FILE),
            "=== PANIC at ms=1 ===\nsecret=AIzaSyDummyKeyValue12345678901234567890\nnormal stack frame\n",
        )
        .unwrap();

        let log = TelemetryLog::with_storage(dir.clone(), "0.1.21", true);
        log.record("tool_call", "open_app Chrome", Some(55), true, None);
        let status = log.diagnostics_status_with_ips_dirs(std::slice::from_ref(&ips_dir));
        assert_eq!(status.recent_ips_reports.len(), 1);
        assert_eq!(
            status.recent_ips_reports[0].exception_type.as_deref(),
            Some("EXC_BAD_ACCESS")
        );
        assert_eq!(
            status.recent_ips_reports[0].signal.as_deref(),
            Some("SIGSEGV")
        );
        assert_eq!(status.recent_ips_reports[0].faulting_thread, Some(0));
        assert_eq!(
            status.recent_ips_reports[0].faulting_thread_name.as_deref(),
            Some("tokio-rt-worker")
        );
        assert_eq!(
            status.recent_ips_reports[0].faulting_frames,
            vec!["#00 [gemdive] gd_focus +64 (off=9634072)".to_string()]
        );
        let tail = status.crash_log_tail.as_deref().unwrap();
        assert!(!tail.contains("AIzaSyDummyKeyValue"));
        assert!(tail.contains("normal stack frame"));

        let exported = log
            .export_diagnostics_bundle_with_ips_dirs("0.1.21", std::slice::from_ref(&ips_dir))
            .unwrap();
        assert!(Path::new(&exported.path).exists());
        assert!(exported.crash_log_present);
        assert_eq!(exported.ips_reports_found, 1);
        assert!(exported.event_count >= 1);
        let bundle_raw = fs::read_to_string(&exported.path).unwrap();
        assert!(!bundle_raw.contains("AIzaSyDummyKeyValue"));
        assert!(bundle_raw.contains("EXC_BAD_ACCESS"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn panic_flight_recorder_is_nonblocking_when_locked_and_scrubs_secrets() {
        let dir = temp_dir("panic-fr");
        let log = TelemetryLog::with_storage(dir.clone(), "0.1.21", true);
        log.record("hotkey", "Pressed Control+Space", Some(0), true, None);
        log.record(
            "live_event",
            "Auth header",
            None,
            false,
            Some("ghp_1234567890abcdefghijklmnopqrstuvwxyz1234".into()),
        );
        let dump = log.try_capture_panic_flight_recorder("panic in worker", 10);
        assert!(dump.contains("Pressed Control+Space"));
        assert!(dump.contains("Rust panic captured"));
        assert!(!dump.contains("ghp_1234567890"));
        assert!(dump.contains("[redacted]"));

        // Holding the events mutex simulates a panic inside a critical section:
        // try_capture_panic_flight_recorder must NOT deadlock.
        let _held = log.events.lock().unwrap();
        let nonblocking = log.try_capture_panic_flight_recorder("nested panic", 10);
        assert!(nonblocking.contains("telemetry buffer locked during panic"));
        drop(_held);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_large_ips_over_256k_and_merges_in_memory_events_when_persistence_off() {
        let dir = temp_dir("large-ips");
        let ips_dir = dir.join("DiagnosticReports");
        fs::create_dir_all(&ips_dir).unwrap();
        let padding = " ".repeat(2300 * 1024);
        // Include multi-byte UTF-8 glyphs right across the 512-byte fallback window boundary.
        let utf8_pad = "💎".repeat(140);
        let big_ips = format!(
            "{{\"app_name\":\"GemDive\",\"timestamp\":\"2026-12-19 10:20:00\",\"app_version\":\"0.1.20\"}}\n{{\"faultingThread\":2,\"exception\":{{\"type\":\"EXC_CRASH\",\"signal\":\"SIGABRT\",\"note\":\"{utf8_pad}\"}},\"threads\":[{padding}],\"termination\":{{\"indicator\":\"Abort trap: 6\",\"note\":\"{utf8_pad}\"}}}}"
        );
        fs::write(ips_dir.join("GemDive-large.ips"), big_ips).unwrap();

        let log = TelemetryLog::with_storage(dir.clone(), "0.1.21", true);
        log.record("dispatch", "Disk event", Some(10), true, None);
        // Disable persistence, then record an in-memory event.
        log.set_persist_enabled(false);
        log.record("dispatch", "Memory-only event", Some(15), true, None);

        let exported = log
            .export_diagnostics_bundle_with_ips_dirs("0.1.21", std::slice::from_ref(&ips_dir))
            .unwrap();
        let bundle = fs::read_to_string(&exported.path).unwrap();
        assert!(bundle.contains("Disk event"));
        assert!(bundle.contains("Memory-only event"));
        assert!(bundle.contains("EXC_CRASH"));
        assert!(bundle.contains("SIGABRT"));
        assert!(bundle.contains("Abort trap: 6"));

        let _ = fs::remove_dir_all(&dir);
    }
}
