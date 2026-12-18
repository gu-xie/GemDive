use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCheckpoint {
    pub task_id: String,
    pub revision: u64,
    pub phase: String,
    pub goal: String,
    pub completed_steps: u64,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageEntry {
    pub request_id: String,
    pub model: String,
    pub duplex_seconds: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub recorded_at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    pub duplex_seconds: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Minimal SQLite store for redacted task checkpoints and cumulative API usage.
/// Never stores raw screenshots, audio buffers, or API keys.
#[derive(Clone)]
pub struct MemoryStore {
    conn: Arc<Mutex<Connection>>,
}

impl MemoryStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, MemoryError> {
        if let Some(parent) = path.as_ref().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self, MemoryError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, MemoryError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS task_checkpoints (
                 task_id TEXT PRIMARY KEY,
                 revision INTEGER NOT NULL,
                 phase TEXT NOT NULL,
                 goal TEXT NOT NULL,
                 completed_steps INTEGER NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS usage_ledger (
                 request_id TEXT PRIMARY KEY,
                 model TEXT NOT NULL,
                 duplex_seconds INTEGER NOT NULL,
                 input_tokens INTEGER NOT NULL,
                 output_tokens INTEGER NOT NULL,
                 recorded_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS settings (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn save_checkpoint(&self, cp: &TaskCheckpoint) -> Result<(), MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO task_checkpoints (task_id, revision, phase, goal, completed_steps, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(task_id) DO UPDATE SET
                 revision = excluded.revision,
                 phase = excluded.phase,
                 goal = excluded.goal,
                 completed_steps = excluded.completed_steps,
                 updated_at_ms = excluded.updated_at_ms",
            params![
                cp.task_id,
                cp.revision as i64,
                cp.phase,
                cp.goal,
                cp.completed_steps as i64,
                cp.updated_at_ms as i64,
            ],
        )?;
        Ok(())
    }

    pub fn list_checkpoints(&self, limit: usize) -> Result<Vec<TaskCheckpoint>, MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT task_id, revision, phase, goal, completed_steps, updated_at_ms
             FROM task_checkpoints ORDER BY updated_at_ms DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(TaskCheckpoint {
                task_id: row.get(0)?,
                revision: row.get::<_, i64>(1)? as u64,
                phase: row.get(2)?,
                goal: row.get(3)?,
                completed_steps: row.get::<_, i64>(4)? as u64,
                updated_at_ms: row.get::<_, i64>(5)? as u64,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Upserts cumulative counters for `request_id`, storing only monotonic
    /// increases (MAX) per `docs/architecture.html`.
    pub fn record_usage(&self, entry: &UsageEntry) -> Result<(), MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO usage_ledger (request_id, model, duplex_seconds, input_tokens, output_tokens, recorded_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(request_id) DO UPDATE SET
                 duplex_seconds = MAX(duplex_seconds, excluded.duplex_seconds),
                 input_tokens = MAX(input_tokens, excluded.input_tokens),
                 output_tokens = MAX(output_tokens, excluded.output_tokens),
                 recorded_at_ms = excluded.recorded_at_ms",
            params![
                entry.request_id,
                entry.model,
                entry.duplex_seconds as i64,
                entry.input_tokens as i64,
                entry.output_tokens as i64,
                entry.recorded_at_ms as i64,
            ],
        )?;
        Ok(())
    }

    pub fn usage_totals(&self) -> Result<UsageTotals, MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let totals = conn.query_row(
            "SELECT COALESCE(SUM(duplex_seconds), 0), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0)
             FROM usage_ledger",
            [],
            |row| {
                Ok(UsageTotals {
                    duplex_seconds: row.get::<_, i64>(0)? as u64,
                    input_tokens: row.get::<_, i64>(1)? as u64,
                    output_tokens: row.get::<_, i64>(2)? as u64,
                })
            },
        )?;
        Ok(totals)
    }

    pub fn delete_task(&self, task_id: &str) -> Result<(), MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute("DELETE FROM task_checkpoints WHERE task_id = ?1", params![task_id])?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Option<String> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .ok()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn clear_all(&self) -> Result<(), MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute_batch("DELETE FROM task_checkpoints; DELETE FROM usage_ledger;")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_checkpoints_and_monotonic_usage_and_clears() {
        let store = MemoryStore::open_in_memory().unwrap();
        store
            .save_checkpoint(&TaskCheckpoint {
                task_id: "t-1".into(),
                revision: 1,
                phase: "verified".into(),
                goal: "Draft invoice total".into(),
                completed_steps: 3,
                updated_at_ms: 100,
            })
            .unwrap();
        assert_eq!(store.list_checkpoints(10).unwrap().len(), 1);

        store
            .record_usage(&UsageEntry {
                request_id: "int-1".into(),
                model: "gemini-live-duplex-1".into(),
                duplex_seconds: 30,
                input_tokens: 1000,
                output_tokens: 200,
                recorded_at_ms: 100,
            })
            .unwrap();
        // Lower duplicate must not shrink cumulative counters.
        store
            .record_usage(&UsageEntry {
                request_id: "int-1".into(),
                model: "gemini-live-duplex-1".into(),
                duplex_seconds: 10,
                input_tokens: 500,
                output_tokens: 250,
                recorded_at_ms: 120,
            })
            .unwrap();
        let totals = store.usage_totals().unwrap();
        assert_eq!(
            totals,
            UsageTotals {
                duplex_seconds: 30,
                input_tokens: 1000,
                output_tokens: 250,
            }
        );

        store.set_setting("onboarding_dismissed", "1").unwrap();
        assert_eq!(store.get_setting("onboarding_dismissed").as_deref(), Some("1"));
        store.clear_all().unwrap();
        assert!(store.list_checkpoints(10).unwrap().is_empty());
        assert_eq!(store.usage_totals().unwrap(), UsageTotals::default());
        // Settings survive history clear.
        assert_eq!(store.get_setting("onboarding_dismissed").as_deref(), Some("1"));
    }
}
