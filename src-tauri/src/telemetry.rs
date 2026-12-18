//! In-memory response-time and event telemetry ring buffer for debugging
//! end-to-end latency in the Settings & Telemetry panel.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

const MAX_EVENTS: usize = 150;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[derive(Debug, Clone, Serialize)]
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

#[derive(Default)]
pub struct TelemetryLog {
    next_id: AtomicU64,
    turn_started_ms: AtomicU64,
    first_audio_seen: AtomicBool,
    first_transcript_seen: AtomicBool,
    events: Mutex<VecDeque<TelemetryEvent>>,
}

impl TelemetryLog {
    pub fn new() -> Self {
        Self::default()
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
        ev
    }

    pub fn clear(&self) {
        self.turn_started_ms.store(0, Ordering::Release);
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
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
}
