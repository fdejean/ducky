use crate::provider::{ProviderId, ProviderStatus};
use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use std::{fs, path::PathBuf};
use uuid::Uuid;

pub struct Store {
    connection: Connection,
}

impl Store {
    pub fn open() -> Result<Self> {
        let base = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("ducky");
        fs::create_dir_all(&base)?;
        Self::open_at(base.join("ducky.db"))
    }

    pub fn open_at(path: PathBuf) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS sessions (
              id TEXT PRIMARY KEY, prompt TEXT NOT NULL, lead TEXT NOT NULL, reviewer TEXT,
              status TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS provider_observations (
              provider TEXT PRIMARY KEY, status_json TEXT NOT NULL, observed_at TEXT NOT NULL
            );",
        )?;
        Ok(Self { connection })
    }

    pub fn create_session(
        &self,
        prompt: &str,
        lead: ProviderId,
        reviewer: Option<ProviderId>,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        self.connection.execute(
            "INSERT INTO sessions VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?5)",
            params![
                id,
                prompt,
                lead.to_string(),
                reviewer.map(|id| id.to_string()),
                now
            ],
        )?;
        Ok(id)
    }

    pub fn finish_session(&self, id: &str, status: &str) -> Result<()> {
        self.connection.execute(
            "UPDATE sessions SET status=?2, updated_at=?3 WHERE id=?1",
            params![id, status, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn observe(&self, status: &ProviderStatus) -> Result<()> {
        self.connection.execute("INSERT INTO provider_observations VALUES (?1, ?2, ?3)
            ON CONFLICT(provider) DO UPDATE SET status_json=excluded.status_json, observed_at=excluded.observed_at",
            params![status.id.to_string(), serde_json::to_string(status)?, Utc::now().to_rfc3339()])?;
        Ok(())
    }

    pub fn recent_sessions(
        &self,
        limit: usize,
    ) -> Result<Vec<(String, String, String, DateTime<Utc>)>> {
        let mut statement = self.connection.prepare(
            "SELECT id, lead, status, created_at FROM sessions ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = statement.query_map([limit as i64], |row| {
            let raw: String = row.get(3)?;
            let date = DateTime::parse_from_rfc3339(&raw)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, date))
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records_session_lifecycle() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("test.db")).unwrap();
        let id = store
            .create_session("test", ProviderId::Codex, None)
            .unwrap();
        store.finish_session(&id, "complete").unwrap();
        assert_eq!(store.recent_sessions(1).unwrap()[0].2, "complete");
    }
}
