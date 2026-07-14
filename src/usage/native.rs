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
pub async fn probe_all(
    commands: &BTreeMap<ProviderId, String>,
) -> BTreeMap<ProviderId, ProviderMetadata> {
    let codex_command = commands.get(&ProviderId::Codex).cloned();
    let mut tasks = JoinSet::new();
    tasks.spawn(async { (ProviderId::Claude, timeout(PROBE_TIMEOUT, claude()).await) });
    tasks.spawn(async move {
        (
            ProviderId::Codex,
            timeout(PROBE_TIMEOUT, codex(codex_command)).await,
        )
    });
    tasks.spawn(async { (ProviderId::Gemini, timeout(PROBE_TIMEOUT, gemini()).await) });
    tasks.spawn(async { (ProviderId::Mistral, timeout(PROBE_TIMEOUT, mistral()).await) });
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
    let value = curl_json(
        "https://api.anthropic.com/api/oauth/usage",
        token,
        None,
        &["anthropic-beta: oauth-2025-04-20"],
    )
    .await?;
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
    Ok(ProviderMetadata {
        model: None,
        quota_windows: windows,
    })
}

async fn codex(command: Option<String>) -> Result<ProviderMetadata> {
    let command = command.context("Codex is not configured")?;
    let mut child = Command::new(&command)
        .args([
            "app-server",
            "--stdio",
            "-c",
            r#"sandbox_mode="danger-full-access""#,
        ])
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

async fn gemini() -> Result<ProviderMetadata> {
    let credentials = read_json(home(".gemini/oauth_creds.json"))?;
    let token = credentials
        .get("access_token")
        .and_then(Value::as_str)
        .context("Gemini OAuth token is unavailable")?;
    let load = curl_json(
        "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
        token,
        Some(json!({
            "metadata": {
                "ideType": "IDE_UNSPECIFIED",
                "platform": "PLATFORM_UNSPECIFIED",
                "pluginType": "GEMINI"
            }
        })),
        &[],
    )
    .await?;
    let project = load
        .get("cloudaicompanionProject")
        .and_then(Value::as_str)
        .context("Gemini Code Assist project is unavailable")?;
    let quota = curl_json(
        "https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota",
        token,
        Some(json!({"project": project})),
        &[],
    )
    .await?;
    let mut windows = quota
        .get("buckets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|bucket| {
            let remaining = bucket.get("remainingFraction")?.as_f64()?;
            let used = valid_percent((1.0 - remaining) * 100.0)?;
            Some(QuotaWindow {
                label: bucket
                    .get("modelId")
                    .and_then(Value::as_str)
                    .unwrap_or("Gemini quota")
                    .to_owned(),
                used_percent: Some(used),
                window_minutes: None,
                resets_at: parse_time(bucket.get("resetTime").and_then(Value::as_str)),
                source: QuotaSource::ProviderReported,
            })
        })
        .collect::<Vec<_>>();
    windows.sort_by(|a, b| {
        b.used_percent
            .partial_cmp(&a.used_percent)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(ProviderMetadata {
        model: None,
        quota_windows: windows,
    })
}

async fn mistral() -> Result<ProviderMetadata> {
    let sessions = home(".vibe/logs/session");
    let latest = std::fs::read_dir(&sessions)
        .with_context(|| format!("reading {}", sessions.display()))?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .max_by_key(|entry| entry.metadata().and_then(|meta| meta.modified()).ok())
        .context("Vibe has no saved sessions")?;
    let meta = read_json(latest.path().join("meta.json"))?;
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
            source: QuotaSource::ProviderReported,
        }],
    })
}

async fn curl_json(url: &str, token: &str, body: Option<Value>, headers: &[&str]) -> Result<Value> {
    let mut command = Command::new("curl");
    command
        .args([
            "--silent",
            "--show-error",
            "--fail-with-body",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(body) = body {
        command.args(["--json", &body.to_string()]);
    }
    command.arg(url);
    let mut child = command.spawn().context("launching curl")?;
    let mut config = format!("header = \"Authorization: Bearer {token}\"\n");
    for header in headers {
        config.push_str(&format!("header = \"{header}\"\n"));
    }
    child
        .stdin
        .take()
        .context("curl stdin")?
        .write_all(config.as_bytes())
        .await?;
    let output = child.wait_with_output().await?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    serde_json::from_slice(&output.stdout).context("parsing provider usage response")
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
    fn parses_provider_reset_times_and_percentages() {
        assert_eq!(
            parse_time(Some("2026-07-14T00:06:59Z")),
            Some(1_783_987_619)
        );
        assert_eq!(valid_percent(101.0), Some(100.0));
        assert_eq!(valid_percent(f64::NAN), None);
    }
}
