//! What Ducky spent, day by day and model by model.
//!
//! [`super::summaries`] answers "how much, per provider, ever". This answers
//! "how much, on which day, by which model", which is the shape the Stats page
//! draws: an activity graph over a calendar and a line per model over time.
//!
//! The reads here are deliberately thin — they pull rows and hand them to
//! [`fold`], which is a pure function. Every judgement worth testing (which day
//! a moment belongs to, how a streak is counted) lives there rather than in SQL.

use anyhow::Result;
use chrono::{DateTime, Local, NaiveDate, Utc};
use rusqlite::Connection;
use std::collections::BTreeMap;

/// One usage event, as the table stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRow {
    pub captured_at: DateTime<Utc>,
    /// The model the provider reported. `None` for rows written before Ducky
    /// recorded the model, and for providers that never named one.
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// One model's totals across the window being reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTotals {
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl ModelTotals {
    pub fn tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// Everything the Stats page reports, folded out of the raw rows once.
///
/// Both the graph and the model chart need the same numbers sliced differently,
/// so they are computed together rather than by two passes that could disagree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activity {
    /// Tokens per local day. Only days with usage are present.
    pub days: BTreeMap<NaiveDate, u64>,
    /// Tokens per local day per model, for the per-model chart.
    pub days_by_model: BTreeMap<String, BTreeMap<NaiveDate, u64>>,
    /// Every model that spent anything, most tokens first.
    pub models: Vec<ModelTotals>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// The name given to usage whose model the provider never reported.
pub const UNKNOWN_MODEL: &str = "unnamed model";

impl Activity {
    pub fn tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// The model that spent the most tokens.
    pub fn favorite(&self) -> Option<&ModelTotals> {
        self.models.first()
    }

    /// The day that spent the most tokens.
    pub fn busiest_day(&self) -> Option<NaiveDate> {
        self.days
            .iter()
            .max_by_key(|(day, tokens)| (**tokens, **day))
            .map(|(day, _)| *day)
    }
}

/// Folds raw events into per-day and per-model totals.
///
/// Days are local: an event at 9pm belongs to the day the user remembers it, not
/// to tomorrow in UTC.
pub fn fold(rows: impl IntoIterator<Item = UsageRow>) -> Activity {
    let mut activity = Activity::default();
    let mut totals: BTreeMap<String, ModelTotals> = BTreeMap::new();
    for row in rows {
        let day = row.captured_at.with_timezone(&Local).date_naive();
        let tokens = row.input_tokens.saturating_add(row.output_tokens);
        let model = row
            .model
            .filter(|model| !model.trim().is_empty())
            .unwrap_or_else(|| UNKNOWN_MODEL.to_owned());

        *activity.days.entry(day).or_default() += tokens;
        *activity
            .days_by_model
            .entry(model.clone())
            .or_default()
            .entry(day)
            .or_default() += tokens;
        activity.input_tokens = activity.input_tokens.saturating_add(row.input_tokens);
        activity.output_tokens = activity.output_tokens.saturating_add(row.output_tokens);

        let entry = totals.entry(model.clone()).or_insert(ModelTotals {
            model,
            input_tokens: 0,
            output_tokens: 0,
        });
        entry.input_tokens = entry.input_tokens.saturating_add(row.input_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(row.output_tokens);
    }
    activity.models = totals.into_values().collect();
    // Biggest spender first, and ties broken by name so the list does not
    // reshuffle between draws.
    activity
        .models
        .sort_by(|a, b| b.tokens().cmp(&a.tokens()).then(a.model.cmp(&b.model)));
    activity
}

/// Every usage event, oldest first, from this machine's own ledger.
pub fn rows() -> Result<Vec<UsageRow>> {
    read(&super::open()?)
}

/// The same, from a given connection — the seam a test reads through, so that
/// opening the stats panel does not fold the developer's own history.
pub fn rows_at(connection: &Connection) -> Result<Vec<UsageRow>> {
    read(connection)
}

fn read(connection: &Connection) -> Result<Vec<UsageRow>> {
    let mut statement = connection.prepare(
        "SELECT captured_at, model, input_tokens + cache_tokens, output_tokens
         FROM usage_events ORDER BY captured_at",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    Ok(rows
        .filter_map(Result::ok)
        .filter_map(|(captured_at, model, input, output)| {
            Some(UsageRow {
                captured_at: DateTime::parse_from_rfc3339(&captured_at)
                    .ok()?
                    .with_timezone(&Utc),
                model,
                input_tokens: super::counter(input),
                output_tokens: super::counter(output),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn row(local: &str, model: Option<&str>, input: u64, output: u64) -> UsageRow {
        let moment = chrono::NaiveDateTime::parse_from_str(local, "%Y-%m-%d %H:%M").unwrap();
        UsageRow {
            captured_at: Local
                .from_local_datetime(&moment)
                .unwrap()
                .with_timezone(&Utc),
            model: model.map(str::to_owned),
            input_tokens: input,
            output_tokens: output,
        }
    }

    fn day(value: &str) -> NaiveDate {
        value.parse().unwrap()
    }

    #[test]
    fn folds_events_into_days_and_models() {
        let activity = fold([
            row("2026-07-13 09:00", Some("Opus 4.8"), 100, 10),
            row("2026-07-13 11:00", Some("Opus 4.8"), 50, 5),
            row("2026-07-14 09:00", Some("Fable 5"), 1, 2),
        ]);

        assert_eq!(activity.days[&day("2026-07-13")], 165);
        assert_eq!(activity.days[&day("2026-07-14")], 3);
        assert_eq!(activity.input_tokens, 151);
        assert_eq!(activity.output_tokens, 17);
        assert_eq!(activity.favorite().unwrap().model, "Opus 4.8");
        assert_eq!(activity.busiest_day(), Some(day("2026-07-13")));
    }

    /// Models are ranked by what they spent, so the Stats list leads with the
    /// one the user actually uses rather than with whichever sorts first.
    #[test]
    fn models_rank_by_tokens_not_by_name() {
        let activity = fold([
            row("2026-07-13 09:00", Some("Aardvark"), 1, 1),
            row("2026-07-13 09:00", Some("Zebra"), 500, 500),
        ]);

        let ranked: Vec<_> = activity.models.iter().map(|m| m.model.as_str()).collect();
        assert_eq!(ranked, ["Zebra", "Aardvark"]);
    }

    /// A row written before Ducky recorded models still counts toward the
    /// totals; it is named as unknown rather than silently dropped.
    #[test]
    fn usage_with_no_reported_model_is_still_counted() {
        let activity = fold([
            row("2026-07-13 09:00", None, 10, 1),
            row("2026-07-13 09:00", Some("   "), 20, 2),
        ]);

        assert_eq!(activity.tokens(), 33);
        assert_eq!(activity.models.len(), 1);
        assert_eq!(activity.models[0].model, UNKNOWN_MODEL);
    }

    /// An event late in the local evening belongs to the day the user ran it,
    /// even where that is already tomorrow in UTC.
    #[test]
    fn events_are_bucketed_by_local_day() {
        let activity = fold([row("2026-07-13 23:30", Some("Opus 4.8"), 1, 1)]);
        assert_eq!(
            activity.days.keys().collect::<Vec<_>>(),
            [&day("2026-07-13")]
        );
    }

    /// The `model` column arrived after the table. Opening an older database
    /// must migrate it rather than fail every read.
    #[test]
    fn an_older_database_without_the_model_column_is_migrated() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ducky.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "CREATE TABLE usage_events (id INTEGER PRIMARY KEY, provider TEXT NOT NULL,
             captured_at TEXT NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
             cache_tokens INTEGER NOT NULL, cost_usd REAL NOT NULL, reset_at INTEGER, limit_status TEXT);
             INSERT INTO usage_events (provider, captured_at, input_tokens, output_tokens, cache_tokens, cost_usd)
             VALUES ('claude', '2026-07-13T09:00:00Z', 10, 5, 1, 0.01);",
        )
        .unwrap();
        drop(old);

        let connection = super::super::open_at(&path).unwrap();
        let rows = read(&connection).unwrap();

        assert_eq!(rows.len(), 1, "the row written before the column survives");
        assert_eq!(rows[0].model, None);
        assert_eq!(rows[0].input_tokens, 11, "cache counts as input");
    }
}
