//! Live provider usage collectors.
//!
//! These collectors use the same account surfaces as the provider CLIs. They
//! run only during an explicit status refresh and never send a model prompt.
use crate::{
    ProviderId,
    usage::quota::{ProviderMetadata, QuotaSource, QuotaWindow},
};
use anyhow::{Context, Result, anyhow, bail};
use chrono::DateTime;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    task::JoinSet,
    time::timeout,
};

const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// Probe every provider for live usage.
///
/// `commands` is the configured executable per provider, from [`crate::Config`].
/// Only the Codex collector needs it — it talks to `codex app-server` — but it
/// must be the *configured* binary, not the default name, or a user who points
/// Ducky at a wrapper script gets a status panel that silently probes the wrong
/// thing.
/// `cwd` is the directory the conversation is being had in. Only the Vibe
/// collector needs it — its metric is the context of a session, and a session
/// belongs to a directory — but it must be the directory Ducky is actually
/// working in, or the gauge reports a conversation the user is not having.
pub async fn probe_all(
    commands: &BTreeMap<ProviderId, String>,
    cwd: &std::path::Path,
) -> BTreeMap<ProviderId, ProviderMetadata> {
    let codex_command = commands.get(&ProviderId::Codex).cloned();
    let cwd = cwd.to_path_buf();
    let mut tasks = JoinSet::new();
    tasks.spawn(async { (ProviderId::Claude, timeout(PROBE_TIMEOUT, claude()).await) });
    tasks.spawn(async move {
        (
            ProviderId::Codex,
            timeout(PROBE_TIMEOUT, codex(codex_command)).await,
        )
    });
    tasks.spawn(async move {
        (
            ProviderId::Mistral,
            timeout(PROBE_TIMEOUT, mistral(cwd)).await,
        )
    });
    let mut result = BTreeMap::new();
    while let Some(Ok((provider, probe))) = tasks.join_next().await {
        if let Ok(Ok(metadata)) = probe {
            result.insert(provider, metadata);
        }
    }
    result
}

async fn claude() -> Result<ProviderMetadata> {
    let credentials = read_json(home(".claude/.credentials.json"))?;
    let token = credentials
        .pointer("/claudeAiOauth/accessToken")
        .and_then(Value::as_str)
        .context("Claude OAuth token is unavailable")?;
    let value = fetch_json(
        "https://api.anthropic.com/api/oauth/usage",
        token,
        &[("anthropic-beta", "oauth-2025-04-20")],
    )
    .await?;
    Ok(ProviderMetadata {
        model: None,
        quota_windows: claude_windows(&value),
    })
}

/// The account windows in Claude's OAuth usage response.
///
/// Split from [`claude`] so the shape can be tested without a token or a
/// network: everything above is I/O, and this is the whole of the decision. It
/// is also where "missing data is `unknown`, never `0%`" is settled for the
/// gauge — a window Claude declines to quantify is dropped here rather than
/// reported as zero, and the only way to prove that is to hand it one.
fn claude_windows(value: &Value) -> Vec<QuotaWindow> {
    let mut windows = Vec::new();
    for (key, label) in [
        ("five_hour", "current session"),
        ("seven_day", "current week"),
        ("seven_day_opus", "weekly Opus"),
        ("seven_day_sonnet", "weekly Sonnet"),
    ] {
        let Some(window) = value.get(key).filter(|value| !value.is_null()) else {
            continue;
        };
        let Some(used_percent) = window.get("utilization").and_then(Value::as_f64) else {
            continue;
        };
        windows.push(QuotaWindow {
            label: label.into(),
            used_percent: valid_percent(used_percent),
            window_minutes: None,
            resets_at: parse_time(window.get("resets_at").and_then(Value::as_str)),
            source: QuotaSource::ProviderReported,
        });
    }
    windows
}

async fn codex(command: Option<String>) -> Result<ProviderMetadata> {
    let command = command.context("Codex is not configured")?;
    // The same invocation the interactive transport uses. Nothing is run in
    // this server — it is asked one question about the account and killed — so
    // it gets no sandbox override, and the command line of a read-only probe
    // does not say `danger-full-access` anywhere.
    let mut child = Command::new(&command)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("launching Codex app-server")?;
    let mut stdin = child.stdin.take().context("Codex app-server stdin")?;
    let stdout = child.stdout.take().context("Codex app-server stdout")?;
    let mut lines = BufReader::new(stdout).lines();
    write_json_line(
        &mut stdin,
        &json!({
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": {"name": "ducky", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"experimentalApi": true}
            }
        }),
    )
    .await?;
    read_response(&mut lines, 1).await?;
    write_json_line(&mut stdin, &json!({"method": "initialized"})).await?;
    write_json_line(
        &mut stdin,
        &json!({"id": 2, "method": "account/rateLimits/read", "params": null}),
    )
    .await?;
    let response = read_response(&mut lines, 2).await?;
    let _ = child.kill().await;
    let result = response
        .get("result")
        .cloned()
        .context("Codex result missing")?;
    let output = crate::AgentOutput {
        provider: ProviderId::Codex,
        events: vec![crate::AgentEvent::Json(result)],
        success: true,
        exit_code: Some(0),
    };
    Ok(crate::usage::quota::extract(&output))
}

/// Vibe's context usage for the directory Ducky is working in.
///
/// `cwd` is what makes this the *user's* number. Vibe keeps every session it has
/// ever had in one flat directory, so taking the newest of them took whichever
/// session anywhere on the machine had been touched last — another project's,
/// another terminal's, or one from last week. The gauge then showed a percentage
/// that belonged to a conversation the user was not having and that never moved
/// as the one they *were* having grew, which reads exactly like a hard-coded
/// number. Vibe records the directory each session ran in, so the sessions for
/// this one are the only candidates.
async fn mistral(cwd: PathBuf) -> Result<ProviderMetadata> {
    let sessions = home(".vibe/logs/session");
    let latest = std::fs::read_dir(&sessions)
        .with_context(|| format!("reading {}", sessions.display()))?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let meta = read_json(entry.path().join("meta.json")).ok()?;
            in_directory(&meta, &cwd).then_some((entry, meta))
        })
        .max_by_key(|(entry, _)| entry.metadata().and_then(|meta| meta.modified()).ok())
        .context("Vibe has no saved session for this directory")?;
    mistral_metadata(&latest.1)
}

/// Whether a Vibe session was had in `cwd`.
///
/// Split out for the same reason as [`mistral_metadata`]: which sessions are
/// candidates is a decision, and it is the one that went wrong. A session that
/// does not say where it ran is not a match — the alternative is treating an
/// unknown directory as "probably this one", which is how an unrelated
/// conversation's number reached the gauge in the first place.
fn in_directory(meta: &Value, cwd: &std::path::Path) -> bool {
    meta.pointer("/environment/working_directory")
        .and_then(Value::as_str)
        .is_some_and(|directory| std::path::Path::new(directory) == cwd)
}

/// What one Vibe session's `meta.json` says about its context.
///
/// Split from [`mistral`] for the same reason as [`claude_windows`]: finding the
/// newest session directory is I/O, and reading it is a decision. This one is a
/// *session-context* metric and not an account quota — see `AGENTS.md` — so the
/// only thing it may ever produce is the one window below.
fn mistral_metadata(meta: &Value) -> Result<ProviderMetadata> {
    let used = meta
        .pointer("/stats/context_tokens")
        .and_then(Value::as_f64)
        .context("Vibe context usage is unavailable")?;
    let active_model = meta
        .pointer("/config/active_model")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let model_limit = active_model.as_deref().and_then(|active| {
        meta.pointer("/config/models")
            .and_then(Value::as_array)?
            .iter()
            .find(|model| {
                model.get("name").and_then(Value::as_str) == Some(active)
                    || model.get("alias").and_then(Value::as_str) == Some(active)
            })?
            .get("auto_compact_threshold")
            .and_then(Value::as_f64)
    });
    let size = model_limit
        .or_else(|| {
            meta.pointer("/config/auto_compact_threshold")
                .and_then(Value::as_f64)
        })
        .filter(|size| *size > 0.0)
        .context("Vibe context limit is unavailable")?;
    Ok(ProviderMetadata {
        model: active_model,
        quota_windows: vec![QuotaWindow {
            label: "session context".into(),
            used_percent: valid_percent(used / size * 100.0),
            window_minutes: None,
            resets_at: None,
            source: QuotaSource::SessionContext,
        }],
    })
}

/// One authenticated GET, answered as JSON.
///
/// In-process, over the HTTP client the crate already links for the doctor's
/// release checks. This used to shell out to `curl`, which made a binary Ducky
/// never declared a requirement of the Claude gauge — and meant the token
/// travelled through another process's stdin. It stays in this one. The
/// `reqwest::Error` display names the URL and the failure, never the headers.
async fn fetch_json(url: &str, token: &str, headers: &[(&str, &str)]) -> Result<Value> {
    let client = reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .build()
        .context("building the HTTP client")?;
    let mut request = client.get(url).bearer_auth(token);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await.context("requesting provider usage")?;
    let status = response.status();
    let body = response
        .bytes()
        .await
        .context("reading provider usage response")?;
    if !status.is_success() {
        bail!(
            "provider usage request failed with {status}: {}",
            String::from_utf8_lossy(&body).trim()
        );
    }
    serde_json::from_slice(&body).context("parsing provider usage response")
}

async fn write_json_line(stdin: &mut tokio::process::ChildStdin, value: &Value) -> Result<()> {
    stdin.write_all(value.to_string().as_bytes()).await?;
    stdin.write_all(b"\n").await?;
    stdin.flush().await?;
    Ok(())
}

async fn read_response(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    id: i64,
) -> Result<Value> {
    while let Some(line) = lines.next_line().await? {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("id").and_then(Value::as_i64) == Some(id) {
            if let Some(error) = value.get("error") {
                return Err(anyhow!("provider protocol error: {error}"));
            }
            return Ok(value);
        }
    }
    Err(anyhow!("provider protocol closed before response {id}"))
}

fn home(relative: &str) -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(relative)
}

fn read_json(path: PathBuf) -> Result<Value> {
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
}

fn valid_percent(value: f64) -> Option<f64> {
    value.is_finite().then_some(value.clamp(0.0, 100.0))
}

fn parse_time(value: Option<&str>) -> Option<i64> {
    value
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vibe_context_is_scoped_to_the_recorded_working_directory() {
        let cwd = std::path::Path::new("/projects/ducky");
        assert!(in_directory(
            &json!({"environment": {"working_directory": "/projects/ducky"}}),
            cwd
        ));
        for meta in [
            json!({}),
            json!({"environment": {"working_directory": "/projects/other"}}),
            json!({"environment": {"working_directory": null}}),
        ] {
            assert!(!in_directory(&meta, cwd));
        }
    }

    #[test]
    fn parses_provider_reset_times_and_percentages() {
        assert_eq!(
            parse_time(Some("2026-07-14T00:06:59Z")),
            Some(1_783_987_619)
        );
        assert_eq!(valid_percent(101.0), Some(100.0));
        assert_eq!(valid_percent(f64::NAN), None);
    }

    /// The shape Claude's OAuth usage surface actually returns, with every
    /// window populated.
    fn claude_usage() -> Value {
        json!({
            "five_hour": {"utilization": 42.0, "resets_at": "2026-07-14T00:06:59Z"},
            "seven_day": {"utilization": 7.5, "resets_at": "2026-07-20T00:00:00Z"},
            "seven_day_opus": {"utilization": 0.0, "resets_at": "2026-07-20T00:00:00Z"},
            "seven_day_sonnet": {"utilization": 99.0, "resets_at": "2026-07-20T00:00:00Z"}
        })
    }

    #[test]
    fn claude_reports_every_window_it_is_given() {
        let windows = claude_windows(&claude_usage());
        let labels: Vec<&str> = windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "current session",
                "current week",
                "weekly Opus",
                "weekly Sonnet"
            ]
        );
        assert_eq!(windows[0].used_percent, Some(42.0));
        assert_eq!(windows[0].resets_at, Some(1_783_987_619));
        assert!(
            windows
                .iter()
                .all(|w| w.source == QuotaSource::ProviderReported)
        );
    }

    /// The rule, at the layer where it reaches the gauge. `usage::quota` proves
    /// it for a window parsed out of a *run*; this is the live account probe,
    /// which is the other way a percentage gets on screen — and the two derive it
    /// independently, so covering one says nothing about the other.
    ///
    /// A window Claude declines to quantify must vanish, not arrive as zero: an
    /// absent `utilization` means "not saying", and `0%` means "you have used
    /// nothing", which is the most reassuring possible way to be wrong.
    #[test]
    fn a_window_claude_will_not_quantify_is_dropped_rather_than_called_zero() {
        let windows = claude_windows(&json!({
            // Present, but says nothing about how much is used.
            "five_hour": {"resets_at": "2026-07-14T00:06:59Z"},
            "seven_day": {"utilization": null},
            "seven_day_opus": null,
            "seven_day_sonnet": {"utilization": 12.0}
        }));
        assert_eq!(
            windows.len(),
            1,
            "only the window that reported a number may appear: {windows:?}"
        );
        assert_eq!(windows[0].label, "weekly Sonnet");
        assert_eq!(windows[0].used_percent, Some(12.0));
    }

    /// A reset time is not evidence of remaining percentage. The window above
    /// carries one and is still dropped; this pins that it is the number, and
    /// only the number, that earns a place on the gauge.
    #[test]
    fn an_empty_response_reports_nothing_rather_than_a_full_quota() {
        assert!(claude_windows(&json!({})).is_empty());
        assert!(claude_windows(&Value::Null).is_empty());
        assert!(
            claude_windows(&json!({"five_hour": {"resets_at": "2026-07-14T00:06:59Z"}})).is_empty(),
            "a reset time alone said how much was left"
        );
    }

    /// Claude has reported a utilization above 100 during a rollout. It is
    /// clamped rather than dropped — "over the limit" is still a number, and the
    /// gauge can draw it — but it must never leave the range the bar assumes.
    #[test]
    fn a_percentage_outside_the_gauge_is_clamped_not_dropped() {
        let windows = claude_windows(&json!({"five_hour": {"utilization": 137.0}}));
        assert_eq!(windows[0].used_percent, Some(100.0));

        let broken = claude_windows(&json!({"five_hour": {"utilization": "lots"}}));
        assert!(
            broken.is_empty(),
            "a utilization that is not a number is not a utilization"
        );
    }

    fn vibe_meta(config: Value) -> Value {
        json!({"stats": {"context_tokens": 40_000.0}, "config": config})
    }

    /// Vibe names its active model by `alias` as often as by `name`, and the
    /// limit lives on whichever entry matches. Missing either lookup silently
    /// falls back to the global threshold, which is a different number.
    #[test]
    fn vibe_finds_the_context_limit_by_either_name_or_alias() {
        for key in ["name", "alias"] {
            let meta = vibe_meta(json!({
                "active_model": "devstral",
                "models": [
                    {"name": "other", "alias": "other", "auto_compact_threshold": 1.0},
                    {key: "devstral", "auto_compact_threshold": 80_000.0}
                ],
                "auto_compact_threshold": 999.0
            }));
            let metadata = mistral_metadata(&meta).expect("a model with a limit");
            assert_eq!(
                metadata.quota_windows[0].used_percent,
                Some(50.0),
                "the limit was not found by {key}, so the global fallback was used instead"
            );
            assert_eq!(metadata.model.as_deref(), Some("devstral"));
        }
    }

    #[test]
    fn vibe_falls_back_to_the_global_context_limit() {
        let meta = vibe_meta(json!({"auto_compact_threshold": 160_000.0}));
        let metadata = mistral_metadata(&meta).expect("a global limit is enough");
        assert_eq!(metadata.quota_windows[0].used_percent, Some(25.0));
        assert_eq!(metadata.quota_windows[0].label, "session context");
        assert_eq!(
            metadata.quota_windows[0].source,
            QuotaSource::SessionContext,
            "a context window is not account quota and must not be typed as one"
        );
        assert_eq!(
            metadata.quota_windows[0].resets_at, None,
            "a context window does not reset on a clock"
        );
    }

    /// A zero limit is the divide-by-zero: `used / 0.0` is `inf`, which
    /// `valid_percent` would reject — but only after the division. Rejecting the
    /// limit first means the probe reports *nothing*, which is honest, rather
    /// than a window whose percentage is unknown for a reason nobody can name.
    #[test]
    fn vibe_reports_nothing_rather_than_dividing_by_a_zero_limit() {
        for limit in [json!(0.0), json!(-1.0)] {
            let meta = vibe_meta(json!({"auto_compact_threshold": limit}));
            assert!(
                mistral_metadata(&meta).is_err(),
                "a limit of {limit} produced a context percentage"
            );
        }
        assert!(
            mistral_metadata(&vibe_meta(json!({}))).is_err(),
            "no limit at all produced a context percentage"
        );
        assert!(
            mistral_metadata(&json!({"config": {"auto_compact_threshold": 1000.0}})).is_err(),
            "no usage at all produced a context percentage"
        );
    }
}
