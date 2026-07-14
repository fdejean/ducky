//! What a provider says about itself once it has run: the model it really used,
//! and the session id needed to resume it.
//!
//! This reads the raw event log after the fact. The same facts now arrive live
//! through [`crate::agent::event::RunEvent`], and the two should be collapsed
//! into one; see AGENTS.md.

use crate::provider::{AgentEvent, AgentOutput, ProviderId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

/// A concrete model reported by a provider, or the model Ducky requested when
/// the provider's event protocol does not repeat that information.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelIdentity {
    pub id: String,
    pub display_name: String,
}

/// Models involved in one agent run. Additional models can be subagents,
/// routers, or provider fallbacks; current CLI protocols do not consistently
/// identify which of those roles caused the extra model invocation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelMetadata {
    pub primary: Option<ModelIdentity>,
    pub additional: Vec<ModelIdentity>,
}

impl ModelMetadata {
    pub fn all(&self) -> impl Iterator<Item = &ModelIdentity> {
        self.primary.iter().chain(&self.additional)
    }
}

/// Extract actual model IDs from a completed provider run.
///
/// `requested_model` is retained as the primary model only when the provider
/// emitted no model metadata. This is common for `codex exec --json` and Vibe's
/// programmatic JSON formatter.
pub fn extract_model_metadata(
    output: &AgentOutput,
    requested_model: Option<&str>,
) -> ModelMetadata {
    let mut primary_candidates = Vec::new();
    let mut observed_models = Vec::new();

    for event in &output.events {
        let AgentEvent::Json(value) = event else {
            continue;
        };
        match output.provider {
            ProviderId::Claude => {
                collect_claude(value, &mut primary_candidates, &mut observed_models)
            }
            ProviderId::Codex => {
                collect_codex(value, &mut primary_candidates, &mut observed_models)
            }
            ProviderId::Gemini => {
                collect_gemini(value, &mut primary_candidates, &mut observed_models)
            }
            ProviderId::Mistral => {
                collect_mistral(value, &mut primary_candidates, &mut observed_models)
            }
        }
    }

    let primary_id = first_nonempty(&primary_candidates)
        .or_else(|| first_nonempty(&observed_models))
        .or_else(|| {
            requested_model
                .filter(|model| !model.trim().is_empty())
                .map(str::to_owned)
        });

    let mut seen = HashSet::new();
    let primary = primary_id.map(|id| {
        seen.insert(id.clone());
        identity(output.provider, id)
    });
    let additional = observed_models
        .into_iter()
        .chain(primary_candidates)
        .filter(|id| !id.trim().is_empty() && seen.insert(id.clone()))
        .map(|id| identity(output.provider, id))
        .collect();

    ModelMetadata {
        primary,
        additional,
    }
}

/// Extract the provider-native conversation identifier needed to resume the
/// exact CLI session in an interactive terminal.
pub fn extract_session_id(output: &AgentOutput) -> Option<String> {
    let paths: &[&str] = match output.provider {
        ProviderId::Claude | ProviderId::Gemini | ProviderId::Mistral => &[
            "/session_id",
            "/sessionId",
            "/params/session_id",
            "/params/sessionId",
        ],
        ProviderId::Codex => &[
            "/thread_id",
            "/threadId",
            "/thread/id",
            "/params/thread/id",
            "/params/threadId",
        ],
    };
    output.events.iter().find_map(|event| {
        let AgentEvent::Json(value) = event else {
            return None;
        };
        paths.iter().find_map(|path| {
            value
                .pointer(path)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        })
    })
}

fn collect_claude(value: &Value, primary: &mut Vec<String>, observed: &mut Vec<String>) {
    if value.get("type").and_then(Value::as_str) == Some("system")
        && value.get("subtype").and_then(Value::as_str) == Some("init")
    {
        push_pointer(value, "/model", primary);
    }
    push_object_keys(value.pointer("/modelUsage"), observed);
    push_object_keys(value.pointer("/model_usage"), observed);
}

fn collect_codex(value: &Value, primary: &mut Vec<String>, observed: &mut Vec<String>) {
    // The first two shapes are used in Codex's persisted session stream. The
    // remaining paths cover app-server thread events and future JSONL events.
    for path in [
        "/payload/thread_settings/model",
        "/payload/model",
        "/params/thread/model",
        "/thread/model",
        "/turn/model",
        "/model",
    ] {
        push_pointer(value, path, primary);
    }
    for path in [
        "/modelUsage",
        "/model_usage",
        "/stats/models",
        "/usage/models",
    ] {
        push_object_keys(value.pointer(path), observed);
    }
}

fn collect_gemini(value: &Value, primary: &mut Vec<String>, observed: &mut Vec<String>) {
    if value.get("type").and_then(Value::as_str) == Some("init") {
        push_pointer(value, "/model", primary);
    }
    // Non-streaming JSON retains per-model statistics, including models used
    // by routing and subagents. The streaming result intentionally aggregates.
    push_object_keys(value.pointer("/stats/models"), observed);
}

fn collect_mistral(value: &Value, primary: &mut Vec<String>, observed: &mut Vec<String>) {
    // Vibe ACP exposes the active alias through model state/config options.
    // Its `--output json|streaming` message objects contain no model field.
    for path in [
        "/models/current_model_id",
        "/model_state/current_model_id",
        "/session_model_state/current_model_id",
        "/config/active_model",
        "/active_model",
        "/params/model",
        "/model",
    ] {
        push_pointer(value, path, primary);
    }
    push_object_keys(value.pointer("/stats/models"), observed);
}

fn push_pointer(value: &Value, pointer: &str, destination: &mut Vec<String>) {
    if let Some(model) = value.pointer(pointer).and_then(Value::as_str)
        && !model.trim().is_empty()
    {
        destination.push(model.to_owned());
    }
}

fn push_object_keys(value: Option<&Value>, destination: &mut Vec<String>) {
    if let Some(models) = value.and_then(Value::as_object) {
        destination.extend(models.keys().filter(|key| !key.trim().is_empty()).cloned());
    }
}

fn first_nonempty(models: &[String]) -> Option<String> {
    models
        .iter()
        .find(|model| !model.trim().is_empty())
        .cloned()
}

fn identity(provider: ProviderId, id: String) -> ModelIdentity {
    ModelIdentity {
        display_name: friendly_model_name(provider, &id),
        id,
    }
}

pub fn friendly_model_name(provider: ProviderId, id: &str) -> String {
    match provider {
        ProviderId::Claude => friendly_claude(id),
        ProviderId::Codex => friendly_codex(id),
        ProviderId::Gemini => friendly_gemini(id),
        ProviderId::Mistral => friendly_mistral(id),
    }
}

fn friendly_claude(id: &str) -> String {
    let lower = id.to_ascii_lowercase();
    let family = ["opus", "sonnet", "haiku", "fable"]
        .into_iter()
        .find(|family| lower.contains(family));
    let Some(family) = family else {
        return title_identifier(id);
    };
    let version = version_after(&lower, family);
    match version {
        Some(version) => format!("Claude {} {version}", title_word(family)),
        None => format!("Claude {}", title_word(family)),
    }
}

fn friendly_codex(id: &str) -> String {
    let lower = id.to_ascii_lowercase();
    if lower == "codex-mini-latest" {
        return "Codex Mini".to_owned();
    }
    if let Some(rest) = lower.strip_prefix("gpt-") {
        let mut parts = rest.split('-');
        let version = parts.next().unwrap_or_default();
        let suffix = parts.map(title_word).collect::<Vec<_>>().join(" ");
        return if suffix.is_empty() {
            format!("GPT-{version}")
        } else {
            format!("GPT-{version} {suffix}")
        };
    }
    title_identifier(id)
}

fn friendly_gemini(id: &str) -> String {
    let lower = id.to_ascii_lowercase();
    let rest = lower.strip_prefix("gemini-").unwrap_or(&lower);
    let words = rest
        .split('-')
        .map(title_word)
        .collect::<Vec<_>>()
        .join(" ");
    if words.is_empty() {
        "Gemini".to_owned()
    } else {
        format!("Gemini {words}")
    }
}

fn friendly_mistral(id: &str) -> String {
    match id.to_ascii_lowercase().as_str() {
        "mistral-medium-3.5" | "mistral-vibe-cli-latest" => "Mistral Medium 3.5".to_owned(),
        "devstral-small" | "devstral-small-latest" => "Devstral Small".to_owned(),
        "local" | "devstral" => "Devstral Local".to_owned(),
        _ => title_identifier(id),
    }
}

fn version_after(id: &str, family: &str) -> Option<String> {
    let rest = id.split_once(family)?.1.trim_start_matches('-');
    let components = rest
        .split('-')
        .take_while(|part| part.chars().all(|character| character.is_ascii_digit()))
        .collect::<Vec<_>>();
    (!components.is_empty()).then(|| components.join("."))
}

fn title_identifier(id: &str) -> String {
    id.split(['-', '_'])
        .filter(|part| !part.is_empty() && *part != "latest")
        .map(title_word)
        .collect::<Vec<_>>()
        .join(" ")
}

fn title_word(word: &str) -> String {
    let mut characters = word.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn output(provider: ProviderId, events: Vec<Value>) -> AgentOutput {
        AgentOutput {
            provider,
            events: events.into_iter().map(AgentEvent::Json).collect(),
            success: true,
            exit_code: Some(0),
        }
    }

    #[test]
    fn claude_uses_init_as_primary_and_model_usage_for_subagents() {
        let metadata = extract_model_metadata(
            &output(
                ProviderId::Claude,
                vec![
                    json!({"type":"system","subtype":"init","model":"claude-opus-4-8"}),
                    json!({"type":"result","modelUsage":{
                        "claude-opus-4-8":{"inputTokens":2},
                        "claude-haiku-4-5":{"inputTokens":12}
                    }}),
                ],
            ),
            Some("sonnet"),
        );

        assert_eq!(metadata.primary.unwrap().display_name, "Claude Opus 4.8");
        assert_eq!(metadata.additional[0].id, "claude-haiku-4-5");
        assert_eq!(metadata.additional[0].display_name, "Claude Haiku 4.5");
    }

    #[test]
    fn codex_reads_persisted_settings_and_extra_usage_models() {
        let metadata = extract_model_metadata(
            &output(
                ProviderId::Codex,
                vec![json!({
                    "type":"event_msg",
                    "payload":{"type":"thread_settings_applied","thread_settings":{"model":"gpt-5.6-sol"}},
                    "stats":{"models":{"gpt-5.6-luna":{}}}
                })],
            ),
            None,
        );

        assert_eq!(metadata.primary.unwrap().display_name, "GPT-5.6 Sol");
        assert_eq!(metadata.additional[0].display_name, "GPT-5.6 Luna");
    }

    #[test]
    fn codex_preserves_requested_model_when_jsonl_omits_it() {
        let metadata = extract_model_metadata(
            &output(
                ProviderId::Codex,
                vec![json!({"type":"thread.started","thread_id":"abc"})],
            ),
            Some("gpt-5.6-terra"),
        );

        assert_eq!(metadata.primary.unwrap().display_name, "GPT-5.6 Terra");
        assert!(metadata.additional.is_empty());
    }

    #[test]
    fn gemini_reports_routed_models_from_stats() {
        let metadata = extract_model_metadata(
            &output(
                ProviderId::Gemini,
                vec![
                    json!({"type":"init","session_id":"abc","model":"gemini-3-pro-preview"}),
                    json!({"response":"done","stats":{"models":{
                        "gemini-3-pro-preview":{},
                        "gemini-2.5-flash-lite":{}
                    }}}),
                ],
            ),
            Some("auto"),
        );

        assert_eq!(
            metadata.primary.unwrap().display_name,
            "Gemini 3 Pro Preview"
        );
        assert_eq!(metadata.additional[0].display_name, "Gemini 2.5 Flash Lite");
    }

    #[test]
    fn mistral_reads_acp_state_or_falls_back_to_requested_alias() {
        let acp = extract_model_metadata(
            &output(
                ProviderId::Mistral,
                vec![json!({"models":{"current_model_id":"mistral-medium-3.5"}})],
            ),
            Some("devstral-small"),
        );
        assert_eq!(acp.primary.unwrap().display_name, "Mistral Medium 3.5");

        let programmatic = extract_model_metadata(
            &output(
                ProviderId::Mistral,
                vec![json!({"role":"assistant","content":"Hello"})],
            ),
            Some("devstral-small"),
        );
        assert_eq!(programmatic.primary.unwrap().display_name, "Devstral Small");
    }

    #[test]
    fn extracts_native_session_ids_defensively() {
        for (provider, event, expected) in [
            (
                ProviderId::Claude,
                json!({"type":"system","session_id":"claude-session"}),
                "claude-session",
            ),
            (
                ProviderId::Codex,
                json!({"type":"thread.started","thread_id":"codex-thread"}),
                "codex-thread",
            ),
            (
                ProviderId::Gemini,
                json!({"type":"init","session_id":"gemini-session"}),
                "gemini-session",
            ),
            (
                ProviderId::Mistral,
                json!({"type":"ducky.session","session_id":"vibe-session"}),
                "vibe-session",
            ),
        ] {
            assert_eq!(
                extract_session_id(&output(provider, vec![event])).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            extract_session_id(&output(
                ProviderId::Claude,
                vec![json!({"session_id":"  "})]
            )),
            None
        );
    }
}
