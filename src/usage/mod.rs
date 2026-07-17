//! Tokens, cost, and quota: what a run spent and what is left.
//!
//! Three different things wear this name, so they are kept apart: this module
//! records what Ducky itself observed, [`quota`] reads what a provider reported
//! about its own limits, and [`native`] asks the provider's account API.

pub mod activity;
pub mod native;
pub mod quota;

use crate::{AgentEvent, AgentOutput, ProviderId};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::{fs, path::PathBuf};

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct UsageSample {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_tokens: u64,
    pub cost_usd: f64,
    pub reset_at: Option<i64>,
    pub limit_status: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UsageSummary {
    pub provider: ProviderId,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_tokens: u64,
    pub cost_usd: f64,
    pub last_used: DateTime<Utc>,
    pub reset_at: Option<DateTime<Utc>>,
    pub limit_status: Option<String>,
}

/// Reads an agent's stream for what it spent, and records it.
///
/// `model` is the model the provider said it actually used, which is not always
/// the one that was asked for and is never in the usage numbers themselves. It
/// is passed in because only the caller, holding the finished run, knows it.
pub fn capture(output: &AgentOutput, model: Option<&str>) -> Result<UsageSample> {
    let mut sample = UsageSample::default();
    for event in &output.events {
        let AgentEvent::Json(value) = event else {
            continue;
        };
        sample.input_tokens = sample.input_tokens.max(find_u64(
            value,
            &[
                "input_tokens",
                "inputTokens",
                "prompt_tokens",
                "promptTokenCount",
            ],
        ));
        sample.output_tokens = sample.output_tokens.max(find_u64(
            value,
            &[
                "output_tokens",
                "outputTokens",
                "completion_tokens",
                "candidatesTokenCount",
            ],
        ));
        sample.cache_tokens = sample.cache_tokens.max(find_u64(
            value,
            &[
                "cache_read_input_tokens",
                "cached_input_tokens",
                "cacheReadInputTokens",
            ],
        ));
        sample.cost_usd = sample
            .cost_usd
            .max(find_f64(value, &["total_cost_usd", "costUSD", "cost_usd"]));
        sample.reset_at = sample
            .reset_at
            .or_else(|| find_i64(value, &["resetsAt", "reset_at"]));
        if value.get("type").and_then(Value::as_str) == Some("rate_limit_event") {
            sample.limit_status = value
                .pointer("/rate_limit_info/status")
                .or_else(|| value.get("status"))
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
    }
    record(output.provider, model, &sample)?;
    Ok(sample)
}

pub fn summaries() -> Result<Vec<UsageSummary>> {
    let connection = open()?;
    let mut statement = connection.prepare("SELECT provider, COUNT(*), COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0), COALESCE(SUM(cache_tokens),0), COALESCE(SUM(cost_usd),0), MAX(captured_at), MAX(reset_at), MAX(limit_status) FROM usage_events GROUP BY provider ORDER BY provider")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, f64>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, Option<i64>>(7)?,
            row.get::<_, Option<String>>(8)?,
        ))
    })?;
    let mut result = Vec::new();
    for row in rows {
        let (provider, requests, input, output, cache, cost, last, reset, status) = row?;
        let Ok(provider) = provider.parse() else {
            continue;
        };
        result.push(UsageSummary {
            provider,
            requests: counter(requests),
            input_tokens: counter(input),
            output_tokens: counter(output),
            cache_tokens: counter(cache),
            cost_usd: cost,
            last_used: DateTime::parse_from_rfc3339(&last)
                .map(|v| v.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now()),
            reset_at: reset.and_then(|value| DateTime::from_timestamp(value, 0)),
            limit_status: status,
        });
    }
    Ok(result)
}

pub fn format(provider: Option<ProviderId>) -> Result<String> {
    let rows = summaries()?
        .into_iter()
        .filter(|row| provider.is_none_or(|id| row.provider == id))
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return Ok(
            "No usage captured yet. Ducky records structured usage after each completed request."
                .into(),
        );
    }
    let totals = rows.iter().fold((0, 0, 0, 0, 0.0), |a, r| {
        (
            a.0 + r.requests,
            a.1 + r.input_tokens,
            a.2 + r.output_tokens,
            a.3 + r.cache_tokens,
            a.4 + r.cost_usd,
        )
    });
    let mut lines = vec![
        format!(
            "observed total  {} requests · {} input · {} output · {} cached · ${:.4}",
            totals.0,
            compact(totals.1),
            compact(totals.2),
            compact(totals.3),
            totals.4
        ),
        String::new(),
    ];
    for row in rows {
        let reset = row
            .reset_at
            .map(|time| format!(" · resets {}", time.format("%Y-%m-%d %H:%M UTC")))
            .unwrap_or_default();
        let status = row
            .limit_status
            .map(|value| format!(" · {value}"))
            .unwrap_or_default();
        lines.push(format!(
            "{:<8} {:>3} req · {:>6} in · {:>6} out · {:>6} cache · ${:.4}{status}{reset}",
            row.provider,
            row.requests,
            compact(row.input_tokens),
            compact(row.output_tokens),
            compact(row.cache_tokens),
            row.cost_usd
        ));
    }
    lines.push(String::new());
    lines.push("Observed locally from Ducky CLI events; exact subscription capacity is not exposed consistently by providers.".into());
    Ok(lines.join("\n"))
}

fn record(provider: ProviderId, model: Option<&str>, sample: &UsageSample) -> Result<()> {
    open()?.execute("INSERT INTO usage_events (provider,model,captured_at,input_tokens,output_tokens,cache_tokens,cost_usd,reset_at,limit_status) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)", params![provider.to_string(), model, Utc::now().to_rfc3339(), sample.input_tokens as i64, sample.output_tokens as i64, sample.cache_tokens as i64, sample.cost_usd, sample.reset_at, sample.limit_status])?;
    Ok(())
}

pub(super) fn open() -> Result<Connection> {
    let base = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ducky");
    fs::create_dir_all(&base).with_context(|| format!("creating {}", base.display()))?;
    open_at(&base.join("ducky.db"))
}

pub(super) fn open_at(path: &std::path::Path) -> Result<Connection> {
    let connection = Connection::open(path)?;
    connection.execute_batch("CREATE TABLE IF NOT EXISTS usage_events (id INTEGER PRIMARY KEY, provider TEXT NOT NULL, captured_at TEXT NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cache_tokens INTEGER NOT NULL, cost_usd REAL NOT NULL, reset_at INTEGER, limit_status TEXT);")?;
    // `model` arrived after the table did. Rows written before it stay, and read
    // back as a model Ducky cannot name — which is the truth about them.
    if !has_column(&connection, "usage_events", "model")? {
        connection.execute("ALTER TABLE usage_events ADD COLUMN model TEXT", [])?;
    }
    Ok(connection)
}

fn has_column(connection: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut names = statement.query_map([], |row| row.get::<_, String>(1))?;
    Ok(names.any(|name| name.is_ok_and(|name| name == column)))
}

/// SQLite has no unsigned integer, so counters come back as `i64`. A plain
/// `as u64` would turn a negative row — a corrupt or half-written one — into
/// roughly eighteen quintillion tokens on the usage panel. Clamp instead.
fn counter(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn compact(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}m", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}
fn find_u64(value: &Value, keys: &[&str]) -> u64 {
    find_numbers(value, keys)
        .into_iter()
        .map(|v| v as u64)
        .max()
        .unwrap_or(0)
}
fn find_i64(value: &Value, keys: &[&str]) -> Option<i64> {
    find_numbers(value, keys)
        .into_iter()
        .map(|v| v as i64)
        .max()
}
fn find_f64(value: &Value, keys: &[&str]) -> f64 {
    find_numbers(value, keys).into_iter().fold(0.0, f64::max)
}
fn find_numbers(value: &Value, keys: &[&str]) -> Vec<f64> {
    let mut found = Vec::new();
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if keys.contains(&key.as_str())
                    && let Some(number) = value.as_f64()
                {
                    found.push(number);
                }
                found.extend(find_numbers(value, keys));
            }
        }
        Value::Array(items) => {
            for item in items {
                found.extend(find_numbers(item, keys));
            }
        }
        _ => {}
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_claude_usage_shape() {
        let value = serde_json::json!({"usage":{"input_tokens":12,"output_tokens":34,"cache_read_input_tokens":500},"total_cost_usd":0.02,"rate_limit_info":{"resetsAt":1783912800}});
        assert_eq!(find_u64(&value, &["input_tokens"]), 12);
        assert_eq!(find_i64(&value, &["resetsAt"]), Some(1783912800));
        assert_eq!(find_f64(&value, &["total_cost_usd"]), 0.02);
    }
}
