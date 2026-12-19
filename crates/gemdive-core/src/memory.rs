use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("refused to persist secret or credential material")]
    SecretRejected,
    #[error("invalid memory or skill entry: {0}")]
    InvalidInput(String),
}

/// Persistent user/workspace fact stored in SQLite (strictly secret-scrubbed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntry {
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub updated_at_ms: u64,
}

/// One declarative step template inside a reusable multi-step skill.
/// Templates may include `{{param}}` placeholders in strings; every rendered
/// step still passes through `guard::classify` and `guard::validate_batch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillStepTemplate {
    pub action_type: String,
    pub label: String,
    #[serde(default)]
    pub expected_result: String,
    #[serde(default = "default_skill_effect")]
    pub effect: crate::state::EffectKind,
    #[serde(default)]
    pub args: serde_json::Value,
}

fn default_skill_effect() -> crate::state::EffectKind {
    crate::state::EffectKind::Navigate
}

/// Reusable parameterized multi-step workflow persisted in SQLite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSkill {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub params: Vec<String>,
    pub steps: Vec<SkillStepTemplate>,
    pub updated_at_ms: u64,
}

/// Returns `true` when `text` appears to contain API keys, bearer tokens,
/// private keys, or inline credential assignments so secrets are never stored.
pub fn contains_secret_material(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("-----begin") && lower.contains("private key") {
        return true;
    }
    let is_delim = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | ',' | ';' | ')' | '(' | '}' | '{' | '=' | ':' | '@' | '/' | '[' | ']' | '&' | '?'
            )
    };
    // Well-known high-entropy provider key prefixes.
    for prefix in [
        "aiza",       // Google / Gemini API keys (AIza...)
        "sk-proj-",   // OpenAI project keys
        "sk-ant-",    // Anthropic keys
        "sk_live_",   // Stripe live secret keys
        "sk_test_",   // Stripe test secret keys
        "rk_live_",   // Stripe restricted keys
        "ghp_",       // GitHub classic PAT
        "gho_",       // GitHub OAuth
        "ghu_",       // GitHub user-to-server
        "ghs_",       // GitHub server-to-server
        "ghr_",       // GitHub refresh token
        "github_pat_",
        "xoxb-",      // Slack bot token
        "xoxp-",      // Slack user token
        "xoxa-",      // Slack app token
        "xoxr-",      // Slack refresh token
        "xapp-",      // Slack app-level token
        "akia",       // AWS access key ID
        "asia",       // AWS STS access key ID
    ] {
        for token in text.split(is_delim) {
            let t_lower = token.to_ascii_lowercase();
            if let Some(rest) = t_lower.strip_prefix(prefix) {
                if rest.len() >= 10
                    && rest
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                {
                    return true;
                }
            }
        }
    }
    // Generic `sk-<20+ alnum>` secret tokens.
    for token in text.split(is_delim) {
        if let Some(rest) = token.strip_prefix("sk-") {
            if rest.len() >= 20
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            {
                return true;
            }
        }
    }
    // Check ALL `Bearer <token>` authorization header occurrences (not just the first).
    for (idx, _) in lower.match_indices("bearer ") {
        let after = text[idx + 7..].trim_start();
        let tok = after.split(is_delim).next().unwrap_or("");
        if tok.len() >= 16 && !tok.starts_with("{{") {
            return true;
        }
    }
    // Check ALL inline credential assignments (`api_key=...`, `password=...`, etc.).
    for kw in [
        "api_key",
        "apikey",
        "password",
        "passwd",
        "client_secret",
        "access_token",
        "refresh_token",
        "auth_token",
    ] {
        for (pos, _) in lower.match_indices(kw) {
            let after = lower[pos + kw.len()..].trim_start();
            if let Some(rest) = after.strip_prefix('=').or_else(|| after.strip_prefix(':')) {
                let val = rest
                    .trim_start_matches([' ', '"', '\''])
                    .split(|c: char| {
                        c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '}' | '&')
                    })
                    .next()
                    .unwrap_or("");
                if val.len() >= 6 && !val.starts_with("{{") {
                    return true;
                }
            }
        }
    }
    false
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
             );
             CREATE TABLE IF NOT EXISTS agent_memory (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL,
                 tags TEXT NOT NULL DEFAULT '[]',
                 updated_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS saved_skills (
                 name TEXT PRIMARY KEY,
                 description TEXT NOT NULL,
                 params_json TEXT NOT NULL DEFAULT '[]',
                 steps_json TEXT NOT NULL,
                 updated_at_ms INTEGER NOT NULL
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

    /// Saves or updates a persistent workspace/user memory entry after verifying
    /// it contains no secret or credential material.
    pub fn save_memory(
        &self,
        key: &str,
        value: &str,
        tags: &[String],
        now_ms: u64,
    ) -> Result<MemoryEntry, MemoryError> {
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() || key.len() > 128 || key.contains('\0') {
            return Err(MemoryError::InvalidInput("memory key must be 1..=128 chars".into()));
        }
        if value.is_empty() || value.len() > 2048 || value.contains('\0') {
            return Err(MemoryError::InvalidInput("memory value must be 1..=2048 chars".into()));
        }
        if contains_secret_material(key)
            || contains_secret_material(value)
            || tags.iter().any(|t| contains_secret_material(t))
        {
            return Err(MemoryError::SecretRejected);
        }
        let clean_tags: Vec<String> = tags
            .iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty() && t.len() <= 48)
            .take(8)
            .collect();
        let tags_json = serde_json::to_string(&clean_tags).unwrap_or_else(|_| "[]".into());
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO agent_memory (key, value, tags, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(key) DO UPDATE SET
                 value = excluded.value,
                 tags = excluded.tags,
                 updated_at_ms = excluded.updated_at_ms",
            params![key, value, tags_json, now_ms as i64],
        )?;
        Ok(MemoryEntry {
            key: key.to_string(),
            value: value.to_string(),
            tags: clean_tags,
            updated_at_ms: now_ms,
        })
    }

    pub fn list_memories(&self, limit: usize) -> Result<Vec<MemoryEntry>, MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT key, value, tags, updated_at_ms
             FROM agent_memory ORDER BY updated_at_ms DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit.clamp(1, 200) as i64], |row| {
            let tags_raw: String = row.get(2)?;
            let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
            Ok(MemoryEntry {
                key: row.get(0)?,
                value: row.get(1)?,
                tags,
                updated_at_ms: row.get::<_, i64>(3)? as u64,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Case-insensitive multi-token recall across key, value, and tags.
    pub fn recall_memory(&self, query: &str, limit: usize) -> Result<Vec<MemoryEntry>, MemoryError> {
        let tokens: Vec<String> = query
            .to_ascii_lowercase()
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        let all = self.list_memories(200)?;
        if tokens.is_empty() {
            return Ok(all.into_iter().take(limit.max(1)).collect());
        }
        let mut scored: Vec<(usize, MemoryEntry)> = all
            .into_iter()
            .filter_map(|entry| {
                let hay = format!(
                    "{} {} {}",
                    entry.key.to_ascii_lowercase(),
                    entry.value.to_ascii_lowercase(),
                    entry.tags.join(" ").to_ascii_lowercase()
                );
                let hits = tokens.iter().filter(|t| hay.contains(t.as_str())).count();
                (hits > 0).then_some((hits, entry))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.updated_at_ms.cmp(&a.1.updated_at_ms)));
        Ok(scored.into_iter().take(limit.max(1)).map(|(_, e)| e).collect())
    }

    pub fn delete_memory(&self, key: &str) -> Result<bool, MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let rows = conn.execute("DELETE FROM agent_memory WHERE key = ?1", params![key.trim()])?;
        Ok(rows > 0)
    }

    /// Persists a parameterized multi-step workflow skill (1..=MAX_BATCH_STEPS steps).
    /// Rejects invalid slugs, empty/oversized step lists, or embedded secrets.
    pub fn save_skill(&self, skill: &SavedSkill) -> Result<SavedSkill, MemoryError> {
        let name = skill.name.trim();
        if name.is_empty()
            || name.len() > 64
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Err(MemoryError::InvalidInput(
                "skill name must be 1..=64 ASCII letters, digits, '-' or '_'".into(),
            ));
        }
        let desc = skill.description.trim();
        if desc.is_empty() || desc.len() > 400 {
            return Err(MemoryError::InvalidInput(
                "skill description must be 1..=400 chars".into(),
            ));
        }
        if skill.steps.is_empty() || skill.steps.len() > crate::guard::MAX_BATCH_STEPS {
            return Err(MemoryError::InvalidInput(format!(
                "skill must contain 1..={} steps",
                crate::guard::MAX_BATCH_STEPS
            )));
        }
        let params: Vec<String> = skill
            .params
            .iter()
            .map(|p| p.trim().to_string())
            .filter(|p| {
                !p.is_empty()
                    && p.len() <= 48
                    && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
            .collect();
        let params_json = serde_json::to_string(&params).unwrap_or_else(|_| "[]".into());
        let steps_json = serde_json::to_string(&skill.steps)
            .map_err(|e| MemoryError::InvalidInput(e.to_string()))?;
        if contains_secret_material(desc) || contains_secret_material(&steps_json) {
            return Err(MemoryError::SecretRejected);
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO saved_skills (name, description, params_json, steps_json, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(name) DO UPDATE SET
                 description = excluded.description,
                 params_json = excluded.params_json,
                 steps_json = excluded.steps_json,
                 updated_at_ms = excluded.updated_at_ms",
            params![name, desc, params_json, steps_json, skill.updated_at_ms as i64],
        )?;
        Ok(SavedSkill {
            name: name.to_string(),
            description: desc.to_string(),
            params,
            steps: skill.steps.clone(),
            updated_at_ms: skill.updated_at_ms,
        })
    }

    pub fn get_skill(&self, name: &str) -> Result<Option<SavedSkill>, MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT name, description, params_json, steps_json, updated_at_ms
             FROM saved_skills WHERE name = ?1",
        )?;
        let mut rows = stmt.query_map(params![name.trim()], |row| {
            let params_raw: String = row.get(2)?;
            let steps_raw: String = row.get(3)?;
            Ok(SavedSkill {
                name: row.get(0)?,
                description: row.get(1)?,
                params: serde_json::from_str(&params_raw).unwrap_or_default(),
                steps: serde_json::from_str(&steps_raw).unwrap_or_default(),
                updated_at_ms: row.get::<_, i64>(4)? as u64,
            })
        })?;
        match rows.next() {
            Some(Ok(skill)) => Ok(Some(skill)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    pub fn list_skills(&self, limit: usize) -> Result<Vec<SavedSkill>, MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT name, description, params_json, steps_json, updated_at_ms
             FROM saved_skills ORDER BY updated_at_ms DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit.clamp(1, 100) as i64], |row| {
            let params_raw: String = row.get(2)?;
            let steps_raw: String = row.get(3)?;
            Ok(SavedSkill {
                name: row.get(0)?,
                description: row.get(1)?,
                params: serde_json::from_str(&params_raw).unwrap_or_default(),
                steps: serde_json::from_str(&steps_raw).unwrap_or_default(),
                updated_at_ms: row.get::<_, i64>(4)? as u64,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn delete_skill(&self, name: &str) -> Result<bool, MemoryError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let rows = conn.execute("DELETE FROM saved_skills WHERE name = ?1", params![name.trim()])?;
        Ok(rows > 0)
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
