//! Honest provider quota/model metadata extracted from structured events.
use crate::{AgentEvent, AgentOutput, ProviderId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where a [`QuotaWindow`]'s figure came from, which decides what it may be
/// used for.
///
/// Only [`ProviderReported`](Self::ProviderReported) describes the account, and
/// only the account may steer routing. [`SessionContext`](Self::SessionContext)
/// is a provider's own number too, but about one conversation's context window
/// rather than the subscription behind it — Vibe reports nothing else — and a
/// routing policy that read it as quota would move work off a provider for
/// having a long chat. The distinction used to hang on the window's label
/// reading `"session context"`, which is to say on a string nobody checks;
/// it is a variant so that the compiler does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaSource {
    ProviderReported,
    SessionContext,
    ConfiguredEstimate,
    ObservedLocally,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub label: String,
    pub used_percent: Option<f64>,
    pub window_minutes: Option<u64>,
    pub resets_at: Option<i64>,
    pub source: QuotaSource,
}
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ProviderMetadata {
    pub model: Option<String>,
    pub quota_windows: Vec<QuotaWindow>,
}

pub fn extract(output: &AgentOutput) -> ProviderMetadata {
    match output.provider {
        ProviderId::Claude => claude(output),
        ProviderId::Codex => codex(output),
        ProviderId::Mistral => mistral(output),
        // OpenCode is a multi-backend CLI; observed tokens are not account quota.
        ProviderId::OpenCode | ProviderId::Cursor => ProviderMetadata::default(),
    }
}
fn values(output: &AgentOutput) -> impl Iterator<Item = &Value> {
    output.events.iter().filter_map(|event| {
        if let AgentEvent::Json(value) = event {
            Some(value)
        } else {
            None
        }
    })
}
fn string(value: &Value, paths: &[&str]) -> Option<String> {
    paths
        .iter()
        .find_map(|path| value.pointer(path).and_then(Value::as_str))
        .filter(|v| !v.trim().is_empty())
        .map(str::to_owned)
}
fn number(value: &Value, paths: &[&str]) -> Option<f64> {
    paths
        .iter()
        .find_map(|path| value.pointer(path).and_then(Value::as_f64))
}
fn integer(value: &Value, paths: &[&str]) -> Option<i64> {
    paths
        .iter()
        .find_map(|path| value.pointer(path).and_then(Value::as_i64))
}
fn percent(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
}

fn claude(output: &AgentOutput) -> ProviderMetadata {
    let model = values(output)
        .find(|v| {
            v.get("type").and_then(Value::as_str) == Some("system")
                && v.get("subtype").and_then(Value::as_str) == Some("init")
        })
        .and_then(|v| string(v, &["/model"]));
    let quota_windows = values(output)
        .filter(|v| v.get("type").and_then(Value::as_str) == Some("rate_limit_event"))
        .filter_map(|value| {
            let info = value.get("rate_limit_info").unwrap_or(value);
            let raw = number(info, &["/usedPercent", "/used_percent", "/percentUsed"]);
            let used = percent(raw.or_else(|| number(info, &["/utilization"]).map(|v| v * 100.0)));
            let resets_at = integer(info, &["/resetsAt", "/reset_at"]);
            let kind = string(info, &["/rateLimitType", "/rate_limit_type"]);
            (raw.is_some() || used.is_some() || resets_at.is_some() || kind.is_some()).then(|| {
                QuotaWindow {
                    label: kind
                        .unwrap_or_else(|| "subscription".into())
                        .replace('_', " "),
                    used_percent: used,
                    window_minutes: None,
                    resets_at,
                    source: QuotaSource::ProviderReported,
                }
            })
        })
        .collect();
    ProviderMetadata {
        model,
        quota_windows,
    }
}
fn codex(output: &AgentOutput) -> ProviderMetadata {
    let model = values(output).find_map(|value| {
        string(
            value,
            &[
                "/model",
                "/thread/model",
                "/params/thread/model",
                "/payload/thread_settings/model",
            ],
        )
    });
    let mut quota_windows = Vec::new();
    for value in values(output) {
        for root in [
            value.pointer("/result/rateLimits"),
            value.pointer("/params/rateLimits"),
            value.pointer("/rateLimits"),
            value.pointer("/rate_limits"),
        ]
        .into_iter()
        .flatten()
        {
            for (label, window) in [
                ("primary", root.get("primary")),
                ("secondary", root.get("secondary")),
            ] {
                let Some(window) = window else { continue };
                let raw = number(window, &["/usedPercent", "/used_percent"]);
                let used_percent = percent(raw);
                let window_minutes = integer(window, &["/windowDurationMins", "/window_minutes"])
                    .and_then(|v| u64::try_from(v).ok());
                let resets_at = integer(window, &["/resetsAt", "/resets_at"]);
                if raw.is_some() || window_minutes.is_some() || resets_at.is_some() {
                    quota_windows.push(QuotaWindow {
                        label: label.into(),
                        used_percent,
                        window_minutes,
                        resets_at,
                        source: QuotaSource::ProviderReported,
                    });
                }
            }
        }
    }
    ProviderMetadata {
        model,
        quota_windows,
    }
}
fn mistral(output: &AgentOutput) -> ProviderMetadata {
    let model = values(output)
        .find_map(|v| string(v, &["/models/current_model_id", "/active_model", "/model"]));
    let quota_windows = values(output)
        .filter(|value| string(value, &["/session_update"]).as_deref() == Some("usage_update"))
        .filter_map(|value| {
            let used = number(value, &["/used"])?;
            let size = number(value, &["/size"])?;
            (size > 0.0).then(|| QuotaWindow {
                label: "session context".into(),
                used_percent: percent(Some(used / size * 100.0)),
                window_minutes: None,
                resets_at: None,
                source: QuotaSource::SessionContext,
            })
        })
        .collect();
    ProviderMetadata {
        model,
        quota_windows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn output(provider: ProviderId, events: Vec<Value>) -> AgentOutput {
        AgentOutput {
            provider,
            events: events.into_iter().map(AgentEvent::Json).collect(),
            success: true,
            exit_code: Some(0),
        }
    }
    #[test]
    fn opencode_observed_usage_never_becomes_subscription_quota() {
        let metadata = extract(&output(
            ProviderId::OpenCode,
            vec![serde_json::json!({
                "type":"step_finish", "part":{"tokens":{"input":100,"output":20}},
                "usage":{"usedPercent":50}, "allowed":true
            })],
        ));
        assert!(metadata.quota_windows.is_empty());
    }
    #[test]
    fn claude_model_and_unknown_percent() {
        let m = extract(&output(
            ProviderId::Claude,
            vec![
                serde_json::json!({"type":"system","subtype":"init","model":"claude-opus-4-8"}),
                serde_json::json!({"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","resetsAt":1783912800}}),
            ],
        ));
        assert_eq!(m.model.as_deref(), Some("claude-opus-4-8"));
        assert_eq!(m.quota_windows[0].used_percent, None);
    }
    #[test]
    fn codex_exact_windows() {
        let m = extract(&output(
            ProviderId::Codex,
            vec![
                serde_json::json!({"result":{"rateLimits":{"primary":{"usedPercent":25.0,"windowDurationMins":300},"secondary":{"usedPercent":60.0}}}}),
            ],
        ));
        assert_eq!(m.quota_windows.len(), 2);
        assert_eq!(m.quota_windows[0].used_percent, Some(25.0));
    }
    #[test]
    fn invalid_is_unknown_not_zero() {
        let m = extract(&output(
            ProviderId::Codex,
            vec![serde_json::json!({"result":{"rateLimits":{"primary":{"usedPercent":125}}}})],
        ));
        assert_eq!(m.quota_windows[0].used_percent, None);
    }
    #[test]
    fn mistral_acp_context_usage_is_a_percentage() {
        let m = extract(&output(
            ProviderId::Mistral,
            vec![serde_json::json!({
                "session_update": "usage_update",
                "used": 50_000,
                "size": 200_000
            })],
        ));
        assert_eq!(m.quota_windows[0].label, "session context");
        assert_eq!(m.quota_windows[0].used_percent, Some(25.0));
        assert_eq!(
            m.quota_windows[0].source,
            QuotaSource::SessionContext,
            "a context window must say what it is, or routing reads it as quota"
        );
    }
}
