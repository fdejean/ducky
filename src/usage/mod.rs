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
    capture_at(&open()?, output, model)
}

/// Capture a completed run in the supplied ledger.
pub fn capture_at(
    connection: &Connection,
    output: &AgentOutput,
    model: Option<&str>,
) -> Result<UsageSample> {
    let sample = sample(output);
    record_at(connection, output.provider, model, &sample)?;
    Ok(sample)
}

/// What a finished run says it spent.
///
/// Split from [`capture`] so it can be read without writing: `capture` records
/// to the ledger in the user's data directory, so a test of the *numbers* that
/// went through it would spend its time inserting rows into whatever database
/// the machine running it happens to own.
///
/// Normalized protocols supply token deltas. Legacy streams use the maximum
/// reported counter instead: those providers restate running totals as the
/// turn goes, so summing raw counters would count tokens repeatedly.
fn sample(output: &AgentOutput) -> UsageSample {
    // OpenCode's one-shot counters describe individual model steps, not running
    // totals, and every JSON-RPC transport — ACP, and Codex's app-server — reports
    // deltas. Reuse the transcoder that read the stream live rather than add
    // another parser or a recursive max; `normalized_output` picks the one that
    // speaks the protocol the log is in.
    let json_rpc = output
        .events
        .iter()
        .any(|event| matches!(event, AgentEvent::Json(value) if value.get("jsonrpc").is_some()));
    if matches!(output.provider, ProviderId::OpenCode | ProviderId::Cursor) || json_rpc {
        let events = crate::transcode::normalized_output(output.provider, &output.events);
        let mut total = UsageSample::default();
        let mut observed = false;
        for event in events {
            if let crate::agent::event::RunEvent::Usage { sample, .. } = event {
                observed = true;
                total.input_tokens = total.input_tokens.saturating_add(sample.input_tokens);
                total.output_tokens = total.output_tokens.saturating_add(sample.output_tokens);
                total.cache_tokens = total.cache_tokens.saturating_add(sample.cache_tokens);
                total.cost_usd += sample.cost_usd;
            }
        }
        if observed || json_rpc || output.provider == ProviderId::Cursor {
            return total;
        }
        // Legacy OpenCode recordings may expose counters under common names.
    }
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
    sample
}

/// Every provider's totals, from the ledger Ducky writes to on this machine.
pub fn summaries() -> Result<Vec<UsageSummary>> {
    summaries_at(&open()?)
}

/// The same, from a given connection.
///
/// The seam. `summaries` reads the user's own ledger in their data directory,
/// which a test must never do — see AGENTS.md. Anything that wants to show
/// these figures takes a connection so a test can hand it a different one.
pub fn summaries_at(connection: &Connection) -> Result<Vec<UsageSummary>> {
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
    format_at(&open()?, provider)
}

/// Format observed usage from the supplied ledger.
pub fn format_at(connection: &Connection, provider: Option<ProviderId>) -> Result<String> {
    let rows = summaries_at(connection)?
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

/// Write one usage event to a given ledger — the seam, so that a test can seed
/// figures for a panel to show without writing to the user's own history.
pub fn record_at(
    connection: &Connection,
    provider: ProviderId,
    model: Option<&str>,
    sample: &UsageSample,
) -> Result<()> {
    connection.execute("INSERT INTO usage_events (provider,model,captured_at,input_tokens,output_tokens,cache_tokens,cost_usd,reset_at,limit_status) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)", params![provider.to_string(), model, Utc::now().to_rfc3339(), sample.input_tokens as i64, sample.output_tokens as i64, sample.cache_tokens as i64, sample.cost_usd, sample.reset_at, sample.limit_status])?;
    Ok(())
}

pub fn open() -> Result<Connection> {
    let base = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ducky");
    fs::create_dir_all(&base).with_context(|| format!("creating {}", base.display()))?;
    open_at(&base.join("ducky.db"))
}

pub fn open_at(path: &std::path::Path) -> Result<Connection> {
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
    use serde_json::json;

    #[test]
    fn parses_claude_usage_shape() {
        let value = serde_json::json!({"usage":{"input_tokens":12,"output_tokens":34,"cache_read_input_tokens":500},"total_cost_usd":0.02,"rate_limit_info":{"resetsAt":1783912800}});
        assert_eq!(find_u64(&value, &["input_tokens"]), 12);
        assert_eq!(find_i64(&value, &["resetsAt"]), Some(1783912800));
        assert_eq!(find_f64(&value, &["total_cost_usd"]), 0.02);
    }

    fn run(events: Vec<Value>) -> AgentOutput {
        AgentOutput {
            provider: ProviderId::Claude,
            events: events.into_iter().map(AgentEvent::Json).collect(),
            success: true,
            exit_code: Some(0),
        }
    }

    /// A provider restates its running totals as a turn goes, so the same tokens
    /// arrive several times. Summing them bills the user once per event: the
    /// final `input_tokens` here is 100, and a sum would call it 180.
    #[test]
    fn opencode_step_usage_adds_distinct_steps_without_recounting_duplicates() {
        let mut output = run(vec![
            json!({"type":"step_finish","part":{"id":"one","tokens":{"input":10,"output":3},"cost":0.01}}),
            json!({"type":"step_finish","part":{"id":"one","tokens":{"input":10,"output":3},"cost":0.01}}),
            json!({"type":"step_finish","part":{"id":"two","tokens":{"input":15,"output":5,"cache":{"read":2}},"cost":0.02}}),
        ]);
        output.provider = ProviderId::OpenCode;
        let sample = sample(&output);
        assert_eq!(sample.input_tokens, 25);
        assert_eq!(sample.output_tokens, 8);
        assert_eq!(sample.cache_tokens, 2);
        assert!((sample.cost_usd - 0.03).abs() < f64::EPSILON);
    }
    #[test]
    fn vibe_acp_capture_uses_turn_deltas_instead_of_restored_cumulative_totals() {
        let update = |input, output| json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"vibe-test","update":{"sessionUpdate":"usage_update","used":99999,"size":200000,"_meta":{"promptTokens":input,"completionTokens":output,"cachedTokens":0}}}});
        let mut output = run(vec![
            json!({"jsonrpc":"2.0","method":"session/load"}),
            update(1000, 200),
            json!({"jsonrpc":"2.0","method":"session/prompt"}),
            update(1300, 225),
            update(1300, 225),
            json!({"jsonrpc":"2.0","result":{"usage":{"inputTokens":1300,"outputTokens":225}}}),
        ]);
        output.provider = ProviderId::Mistral;
        let usage = sample(&output);
        assert_eq!(usage.input_tokens, 300);
        assert_eq!(usage.output_tokens, 25);
    }

    /// The interactive Codex transport records its turn as app-server JSON-RPC,
    /// and the app-server's token report is not an ACP `usage_update`. Read with
    /// the ACP transcoder — which is what every JSON-RPC log used to get — the
    /// turn recorded as costing nothing while the footer beside it showed the
    /// real count. The same tokens in `exec --json` shape always recorded; the
    /// two shapes must agree.
    #[test]
    fn an_interactive_codex_turn_records_the_tokens_its_app_server_reported() {
        let mut interactive = run(vec![
            json!({"type": "thread.started", "thread_id": "t1"}),
            json!({"jsonrpc": "2.0", "method": "item/completed", "params": {
                "threadId": "t1", "turnId": "u1",
                "item": {"id": "i1", "type": "agentMessage", "text": "done"}}}),
            json!({"jsonrpc": "2.0", "method": "thread/tokenUsage/updated", "params": {
                "threadId": "t1", "turnId": "u1", "tokenUsage": {
                    "last": {"inputTokens": 1200, "cachedInputTokens": 300, "outputTokens": 80},
                    "total": {"inputTokens": 1200, "cachedInputTokens": 300, "outputTokens": 80}}}}),
            json!({"jsonrpc": "2.0", "method": "turn/completed", "params": {
                "threadId": "t1", "turn": {"id": "u1", "status": "completed"}}}),
        ]);
        interactive.provider = ProviderId::Codex;
        let recorded = sample(&interactive);
        assert_eq!(
            (
                recorded.input_tokens,
                recorded.cache_tokens,
                recorded.output_tokens
            ),
            (900, 300, 80),
            "the app-server's report was not read: {recorded:?}"
        );

        let mut one_shot = run(vec![
            json!({"type": "thread.started", "thread_id": "t2"}),
            json!({"type": "turn.completed", "usage": {
                "input_tokens": 1200, "cached_input_tokens": 300, "output_tokens": 80}}),
        ]);
        one_shot.provider = ProviderId::Codex;
        let legacy = sample(&one_shot);
        // `exec --json` reports input inclusive of the cached part, where the
        // app-server transcoder splits the two; the split must add back up.
        assert_eq!(
            recorded.input_tokens + recorded.cache_tokens,
            legacy.input_tokens,
            "the two shapes of the same turn disagree about what was spent"
        );
        assert_eq!(recorded.output_tokens, legacy.output_tokens);
    }

    #[test]
    fn cursor_context_and_tool_fields_are_not_token_usage() {
        let mut output = run(vec![
            json!({"jsonrpc":"2.0", "method":"session/update", "params":{"sessionId":"cursor-fixture", "update":{"sessionUpdate":"usage_update", "used":42,"size":100,"input_tokens":900}}}),
        ]);
        output.provider = ProviderId::Cursor;
        let usage = sample(&output);
        assert_eq!(usage.input_tokens, 0);
        assert_eq!(usage.output_tokens, 0);
    }

    #[test]
    fn a_running_total_restated_is_not_spent_twice() {
        let sample = sample(&run(vec![
            json!({"usage": {"input_tokens": 30, "output_tokens": 5}}),
            json!({"usage": {"input_tokens": 50, "output_tokens": 20}}),
            json!({"usage": {"input_tokens": 100, "output_tokens": 60}}),
        ]));
        assert_eq!(sample.input_tokens, 100);
        assert_eq!(sample.output_tokens, 60);
    }

    /// The counters are searched for recursively by bare key name, so a total
    /// nested anywhere still counts — this is what lets one reader serve every
    /// provider's spelling, and it is also why `max` and not `+`.
    #[test]
    fn a_total_is_found_wherever_the_provider_nests_it() {
        let sample = sample(&run(vec![json!({
            "type": "result",
            "modelUsage": {"claude-opus-4-8": {"inputTokens": 7, "outputTokens": 3}},
            "total_cost_usd": 0.25
        })]));
        assert_eq!(sample.input_tokens, 7);
        assert_eq!(sample.output_tokens, 3);
        assert!((sample.cost_usd - 0.25).abs() < f64::EPSILON);
    }

    /// A run that says nothing about tokens spent nothing it is willing to
    /// report. Zero is the honest answer *here* — unlike a quota percentage,
    /// this is Ducky's own observation, and "it did not say" and "there was
    /// none" are the same thing for a counter that only ever grows.
    #[test]
    fn a_silent_run_reports_nothing_spent() {
        let sample = sample(&run(vec![json!({"type": "system", "subtype": "init"})]));
        assert_eq!(sample, UsageSample::default());
        assert_eq!(sample.limit_status, None);
        assert_eq!(sample.reset_at, None);
    }

    /// `limit_status` is only ever read off a `rate_limit_event`. A status word
    /// on any other event is somebody else's field with the same name.
    #[test]
    fn a_limit_status_is_only_believed_from_a_rate_limit_event() {
        let unrelated = sample(&run(vec![
            json!({"type": "tool_result", "status": "rejected"}),
        ]));
        assert_eq!(
            unrelated.limit_status, None,
            "a tool's own status was read as the account's limit status"
        );

        let reported = sample(&run(vec![json!({
            "type": "rate_limit_event",
            "rate_limit_info": {"status": "allowed", "resetsAt": 1_783_912_800_i64}
        })]));
        assert_eq!(reported.limit_status.as_deref(), Some("allowed"));
        assert_eq!(reported.reset_at, Some(1_783_912_800));
    }

    /// SQLite has no unsigned integer, so a corrupt or half-written row comes
    /// back negative. The cast this replaces would have drawn it as roughly
    /// eighteen quintillion tokens on the usage panel.
    #[test]
    fn a_negative_row_is_clamped_rather_than_wrapped() {
        assert_eq!(counter(-1), 0);
        assert_eq!(counter(i64::MIN), 0);
        assert_eq!(counter(0), 0);
        assert_eq!(counter(i64::MAX), i64::MAX as u64);
    }

    /// The panel is a fixed-width column, so a count is abbreviated once it
    /// stops fitting. The boundaries are exact: 999 is itself, 1000 is `1.0k`.
    #[test]
    fn a_count_is_abbreviated_only_once_it_needs_to_be() {
        assert_eq!(compact(0), "0");
        assert_eq!(compact(999), "999");
        assert_eq!(compact(1_000), "1.0k");
        assert_eq!(compact(999_999), "1000.0k");
        assert_eq!(compact(1_000_000), "1.0m");
        assert_eq!(compact(2_500_000), "2.5m");
    }
}
