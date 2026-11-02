//! Ducky's own records: the turns it has run, and the conversations it is having.
//!
//! Two different things live here, and they answer two different questions. The
//! *ledger* answers "what did I start, and how did it end", which is what
//! `/status` reports. The *conversations* are the thing the user is having (see
//! [`crate::session`]), stored whole so that closing Ducky is not the same as
//! losing them.
//!
//! A conversation is stored as its own JSON document rather than shredded across
//! tables. It is a tree — agents owning tools owning agents — and a schema that
//! could hold that shape would be a worse copy of the one [`crate::session`]
//! already defines. Nothing but Ducky reads this, so nothing but Ducky needs to
//! query inside it; the columns exist only to list conversations without
//! deserializing every one of them.
//!
//! The providers keep their own copies of the parts they served; see
//! [`crate::history`].

use crate::{
    provider::{ProviderId, ProviderStatus},
    session::Conversation,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Local, NaiveDate, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Path, PathBuf},
    str::FromStr,
};
use uuid::Uuid;

/// How a turn ended.
///
/// A turn is `Running` until something says otherwise. `Cancelled` is the answer
/// when nothing did: see [`crate::orchestrator`], which marks an abandoned turn
/// on the way out rather than leaving it `Running` forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    Running,
    Complete,
    Failed,
    Cancelled,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Complete => "complete",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for SessionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SessionStatus {
    type Err = ();

    /// A status the ledger does not recognise is treated as still running, which
    /// is the only reading that cannot invent a completion that never happened.
    fn from_str(value: &str) -> Result<Self, ()> {
        Ok(match value {
            "complete" => Self::Complete,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Running,
        })
    }
}

/// A stored conversation, as the resume picker lists it. The document itself
/// stays on disk until one is chosen: a listing should not deserialize every
/// agent tree Ducky has ever recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    pub turns: usize,
    /// Every provider that served it, oldest first. More than one means the
    /// conversation moved — a quota failover, or the user changing their mind.
    pub providers: Vec<ProviderId>,
    pub cwd: PathBuf,
    pub updated_at: DateTime<Utc>,
}

/// One turn, as the ledger remembers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: String,
    pub provider: ProviderId,
    pub status: SessionStatus,
    pub created_at: DateTime<Utc>,
}

/// What happened on one local day.
///
/// The day is local rather than UTC because this exists to be drawn as an
/// activity graph, and a user reads that graph against their own calendar: a
/// session run at 9pm belongs to the day they remember running it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DayActivity {
    pub sessions: u64,
    /// The longest single session *started* on this day, in seconds. A session
    /// is attributed to the day it began even if it ran past midnight, so that
    /// summing days never counts one session twice.
    pub longest_session_seconds: u64,
}

/// Aggregate activity Ducky can prove from its own local ledger.
///
/// This deliberately says nothing about subscription quota: it counts Ducky
/// sessions and saved conversation turns, which are durable local facts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuckyStatistics {
    pub sessions: u64,
    pub complete: u64,
    pub failed: u64,
    pub cancelled: u64,
    pub running: u64,
    pub conversations: u64,
    pub turns: u64,
    pub providers: Vec<(ProviderId, u64)>,
    /// Sessions per local day, oldest first. Only days that saw a session are
    /// present; the activity graph fills the gaps itself, because it knows the
    /// window it is drawing and this does not.
    pub days: BTreeMap<NaiveDate, DayActivity>,
}

pub struct Store {
    connection: Connection,
    attachment_directory: PathBuf,
}

impl Store {
    pub fn open() -> Result<Self> {
        let base = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("ducky");
        fs::create_dir_all(&base).with_context(|| format!("creating {}", base.display()))?;
        Self::open_at(base.join("ducky.db"))
    }

    pub fn open_at(path: PathBuf) -> Result<Self> {
        let attachment_directory = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("attachments");
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS sessions (
              id TEXT PRIMARY KEY, prompt TEXT NOT NULL, lead TEXT NOT NULL, reviewer TEXT,
              status TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS provider_observations (
              provider TEXT PRIMARY KEY, status_json TEXT NOT NULL, observed_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS conversations (
              id TEXT PRIMARY KEY, cwd TEXT NOT NULL, title TEXT NOT NULL, turns INTEGER NOT NULL,
              providers TEXT NOT NULL, updated_at TEXT NOT NULL, document TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS conversations_by_directory
              ON conversations (cwd, updated_at DESC);",
        )?;
        Ok(Self {
            connection,
            attachment_directory,
        })
    }

    /// Managed attachment storage beside this store, including isolated fixtures.
    pub fn attachment_directory(&self) -> PathBuf {
        self.attachment_directory.clone()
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

    pub fn finish_session(&self, id: &str, status: SessionStatus) -> Result<()> {
        self.connection.execute(
            "UPDATE sessions SET status=?2, updated_at=?3 WHERE id=?1",
            params![id, status.as_str(), Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn observe(&self, status: &ProviderStatus) -> Result<()> {
        self.connection.execute("INSERT INTO provider_observations VALUES (?1, ?2, ?3)
            ON CONFLICT(provider) DO UPDATE SET status_json=excluded.status_json, observed_at=excluded.observed_at",
            params![status.id.to_string(), serde_json::to_string(status)?, Utc::now().to_rfc3339()])?;
        Ok(())
    }

    /// Writes the conversation as it now stands, replacing what was there.
    ///
    /// A conversation is saved whole on every turn rather than appended to. It
    /// is small — prose and a tool tree — and the alternative is a second,
    /// subtly different representation of a turn, which is exactly the thing
    /// [`crate::session`] exists to avoid.
    pub fn save_conversation(&self, conversation: &Conversation) -> Result<()> {
        let providers = conversation
            .providers()
            .iter()
            .map(ProviderId::to_string)
            .collect::<Vec<_>>()
            .join(",");
        self.connection.execute(
            "INSERT INTO conversations VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET cwd=excluded.cwd, title=excluded.title, turns=excluded.turns,
               providers=excluded.providers, updated_at=excluded.updated_at,
               document=excluded.document",
            params![
                conversation.id,
                conversation.cwd.to_string_lossy(),
                conversation.title(),
                conversation.turns.len() as i64,
                providers,
                conversation.updated_at.to_rfc3339(),
                serde_json::to_string(conversation)?,
            ],
        )?;
        Ok(())
    }

    /// Forgets a conversation. For one that never became a conversation: a
    /// session opened and closed, whose only reason to be stored was a worktree
    /// that has since been discarded. Deleting what is not there is not an error.
    pub fn delete_conversation(&self, id: &str) -> Result<()> {
        self.connection
            .execute("DELETE FROM conversations WHERE id=?1", [id])?;
        Ok(())
    }

    /// Reads a conversation back exactly as it was left.
    pub fn load_conversation(&self, id: &str) -> Result<Conversation> {
        let document: String = self
            .connection
            .query_row(
                "SELECT document FROM conversations WHERE id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .with_context(|| format!("no stored conversation {id}"))?;
        serde_json::from_str(&document).with_context(|| format!("reading conversation {id}"))
    }

    /// Stored conversations, newest first. `cwd` restricts them to one working
    /// directory; `None` is every directory, which is what the picker's widened
    /// scope asks for.
    ///
    /// Empty ones are never listed: a Ducky that was opened and closed is not a
    /// conversation, and offering to resume it would be offering nothing.
    pub fn recent_conversations(
        &self,
        cwd: Option<&Path>,
        limit: usize,
    ) -> Result<Vec<ConversationSummary>> {
        let directory = cwd.map(|cwd| cwd.to_string_lossy().into_owned());
        let mut statement = self.connection.prepare(
            "SELECT id, title, turns, providers, cwd, updated_at FROM conversations
             WHERE (turns > 0 OR json_extract(document, '$.worktree') IS NOT NULL) AND (?1 IS NULL OR cwd = ?1)
             ORDER BY updated_at DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![directory, limit as i64], |row| {
            Ok(ConversationSummary {
                id: row.get(0)?,
                title: row.get(1)?,
                turns: row.get::<_, i64>(2)? as usize,
                providers: row
                    .get::<_, String>(3)?
                    .split(',')
                    .filter_map(|name| name.parse().ok())
                    .collect(),
                cwd: PathBuf::from(row.get::<_, String>(4)?),
                updated_at: row
                    .get::<_, String>(5)
                    .ok()
                    .and_then(|raw| DateTime::parse_from_rfc3339(&raw).ok())
                    .map_or_else(Utc::now, |moment| moment.with_timezone(&Utc)),
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// The most recent turns, newest first.
    ///
    /// A row the ledger can no longer make sense of — a provider that no longer
    /// exists — is skipped rather than failing the whole read.
    pub fn recent_sessions(&self, limit: usize) -> Result<Vec<SessionRecord>> {
        let mut statement = self.connection.prepare(
            "SELECT id, lead, status, created_at FROM sessions ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = statement.query_map([limit as i64], |row| {
            let provider = row.get::<_, String>(1)?.parse::<ProviderId>().ok();
            Ok(provider.map(|provider| SessionRecord {
                id: row.get(0).unwrap_or_default(),
                provider,
                status: row
                    .get::<_, String>(2)
                    .ok()
                    .and_then(|status| status.parse().ok())
                    .unwrap_or(SessionStatus::Running),
                created_at: row
                    .get::<_, String>(3)
                    .ok()
                    .and_then(|raw| DateTime::parse_from_rfc3339(&raw).ok())
                    .map_or_else(Utc::now, |moment| moment.with_timezone(&Utc)),
            }))
        })?;
        Ok(rows.filter_map(|row| row.ok().flatten()).collect())
    }

    /// Totals for the Stats panel. Corrupt provider names are ignored, just as
    /// they are in the recent-session list.
    pub fn statistics(&self) -> Result<DuckyStatistics> {
        let mut statistics = DuckyStatistics::default();
        let mut statement = self
            .connection
            .prepare("SELECT status, COUNT(*) FROM sessions GROUP BY status")?;
        for row in statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })? {
            let (status, count) = row?;
            let count = u64::try_from(count).unwrap_or(0);
            statistics.sessions = statistics.sessions.saturating_add(count);
            match status.parse().unwrap_or(SessionStatus::Running) {
                SessionStatus::Complete => statistics.complete = count,
                SessionStatus::Failed => statistics.failed = count,
                SessionStatus::Cancelled => statistics.cancelled = count,
                SessionStatus::Running => statistics.running = count,
            }
        }
        let (conversations, turns) = self.connection.query_row(
            "SELECT COUNT(*), COALESCE(SUM(turns), 0) FROM conversations WHERE turns > 0",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        statistics.conversations = u64::try_from(conversations).unwrap_or(0);
        statistics.turns = u64::try_from(turns).unwrap_or(0);

        let mut statement = self
            .connection
            .prepare("SELECT lead, COUNT(*) FROM sessions GROUP BY lead ORDER BY lead")?;
        statistics.providers = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .filter_map(|row| {
                let (provider, count) = row.ok()?;
                Some((provider.parse().ok()?, u64::try_from(count).unwrap_or(0)))
            })
            .collect();

        // Bucketed here rather than by SQLite's `date()`, which would group by
        // UTC day. The graph is read against a local calendar.
        let mut statement = self
            .connection
            .prepare("SELECT created_at, updated_at FROM sessions")?;
        let spans = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        for span in spans {
            let Ok((created, updated)) = span else {
                continue;
            };
            let Some(created) = parse_time(&created) else {
                continue;
            };
            let day = statistics
                .days
                .entry(created.with_timezone(&Local).date_naive())
                .or_default();
            day.sessions = day.sessions.saturating_add(1);
            // A session still running has no end to measure, and a clock that
            // went backwards must not read as a negative duration.
            let seconds = updated
                .as_deref()
                .and_then(parse_time)
                .map(|updated| u64::try_from((updated - created).num_seconds()).unwrap_or(0))
                .unwrap_or(0);
            day.longest_session_seconds = day.longest_session_seconds.max(seconds);
        }
        Ok(statistics)
    }
}

fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|moment| moment.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn store() -> (tempfile::TempDir, Store) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("test.db")).unwrap();
        (temp, store)
    }

    #[test]
    fn records_session_lifecycle() {
        let (_temp, store) = store();
        let id = store
            .create_session("test", ProviderId::Codex, None)
            .unwrap();
        store.finish_session(&id, SessionStatus::Complete).unwrap();

        let recorded = &store.recent_sessions(1).unwrap()[0];
        assert_eq!(recorded.id, id);
        assert_eq!(recorded.provider, ProviderId::Codex);
        assert_eq!(recorded.status, SessionStatus::Complete);
    }

    #[test]
    fn statistics_counts_local_sessions_conversations_and_turns() {
        let (_temp, store) = store();
        let complete = store
            .create_session("one", ProviderId::Codex, None)
            .unwrap();
        store
            .finish_session(&complete, SessionStatus::Complete)
            .unwrap();
        let failed = store
            .create_session("two", ProviderId::Claude, None)
            .unwrap();
        store
            .finish_session(&failed, SessionStatus::Failed)
            .unwrap();
        store
            .save_conversation(&spoken_for("/work/app", "one", ProviderId::Codex))
            .unwrap();

        let statistics = store.statistics().unwrap();
        assert_eq!(statistics.sessions, 2);
        assert_eq!(statistics.complete, 1);
        assert_eq!(statistics.failed, 1);
        assert_eq!(statistics.conversations, 1);
        assert_eq!(statistics.turns, 1);
        assert_eq!(
            statistics.providers,
            vec![(ProviderId::Claude, 1), (ProviderId::Codex, 1)]
        );
    }

    /// A turn is only ever reported as finished if something finished it. An
    /// unrecognised status must not read as success.
    #[test]
    fn an_unknown_status_reads_as_still_running() {
        assert_eq!(
            "who knows".parse::<SessionStatus>(),
            Ok(SessionStatus::Running)
        );
    }

    fn spoken_for(cwd: &str, prompt: &str, provider: ProviderId) -> Conversation {
        use crate::{
            agent::event::RunEvent,
            agent::tree::{AgentRun, RunRole},
            session::Turn,
        };
        let mut conversation = Conversation::new(PathBuf::from(cwd));
        let mut run = AgentRun::new(RunRole::Primary, provider, None);
        run.apply(RunEvent::Started {
            session_id: Some("native-1".into()),
            model: None,
        });
        run.apply(RunEvent::Text {
            path: Default::default(),
            chunk: "answered".into(),
        });
        conversation.record(Turn::new(prompt.to_owned(), vec![run]));
        conversation
    }

    /// Closing Ducky is not losing the conversation: it comes back with its
    /// turns, its runs, and the provider session behind it.
    #[test]
    fn a_conversation_is_stored_and_comes_back_whole() {
        let (_temp, store) = store();
        let conversation = spoken_for("/work/app", "fix the parser", ProviderId::Codex);
        store.save_conversation(&conversation).unwrap();

        let restored = store.load_conversation(&conversation.id).unwrap();

        assert_eq!(restored.turns.len(), 1);
        assert_eq!(restored.turns[0].prompt, "fix the parser");
        assert_eq!(
            restored.native_session(ProviderId::Codex),
            Some("native-1"),
            "the provider session behind the conversation survives the restart"
        );
    }

    /// A session that was opened and closed has nothing to resume once its
    /// worktree is gone, and is not offered.
    #[test]
    fn a_forgotten_conversation_is_gone_and_forgetting_it_twice_is_fine() {
        let (_temp, store) = store();
        let conversation = spoken_for("/work/app", "fix the parser", ProviderId::Codex);
        store.save_conversation(&conversation).unwrap();
        store.delete_conversation(&conversation.id).unwrap();
        assert!(store.load_conversation(&conversation.id).is_err());
        assert!(store.recent_conversations(None, 10).unwrap().is_empty());
        store.delete_conversation(&conversation.id).unwrap();
    }

    /// Saving is idempotent: a conversation is one row that grows, not a new row
    /// per turn.
    #[test]
    fn saving_a_conversation_twice_updates_it_rather_than_duplicating_it() {
        let (_temp, store) = store();
        let mut conversation = spoken_for("/work/app", "fix the parser", ProviderId::Codex);
        store.save_conversation(&conversation).unwrap();
        conversation.record(crate::session::Turn::new("and test it".into(), Vec::new()));
        store.save_conversation(&conversation).unwrap();

        let listed = store
            .recent_conversations(Some(Path::new("/work/app")), 10)
            .unwrap();

        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].turns, 2);
        assert_eq!(listed[0].providers, [ProviderId::Codex]);
    }

    /// The picker lists this directory's conversations by default and every
    /// directory's when widened, and never offers an empty one to resume.
    #[test]
    fn conversations_are_listed_by_directory_and_never_when_empty() {
        let (_temp, store) = store();
        store
            .save_conversation(&spoken_for(
                "/work/app",
                "fix the parser",
                ProviderId::Codex,
            ))
            .unwrap();
        store
            .save_conversation(&spoken_for(
                "/work/other",
                "add pagination",
                ProviderId::Claude,
            ))
            .unwrap();
        store
            .save_conversation(&Conversation::new(PathBuf::from("/work/app")))
            .unwrap();

        let here = store
            .recent_conversations(Some(Path::new("/work/app")), 10)
            .unwrap();
        assert_eq!(
            here.len(),
            1,
            "an unused conversation is not a conversation"
        );
        assert_eq!(here[0].title, "fix the parser");

        let everywhere = store.recent_conversations(None, 10).unwrap();
        assert_eq!(everywhere.len(), 2);
    }
}
