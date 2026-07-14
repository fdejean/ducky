use crate::{provider::ProviderId, routing_policy::ProviderPolicy};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub routing: RoutingConfig,
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default = "default_providers")]
    pub providers: BTreeMap<ProviderId, ProviderConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingConfig {
    #[serde(default = "default_true")]
    pub adaptive_team: bool,
    #[serde(default = "default_true")]
    pub review_risky_tasks: bool,
    #[serde(default = "default_cooldown")]
    pub cooldown_seconds: u64,
    /// How automatic routing weighs quota and model availability.
    #[serde(default)]
    pub provider_policy: ProviderPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyConfig {
    #[serde(default = "default_true")]
    pub require_launch_approval: bool,
    #[serde(default = "default_true")]
    pub require_integration_approval: bool,
    #[serde(default)]
    pub allow_network_tools: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub review_args: Vec<String>,
    #[serde(default)]
    pub strengths: Vec<String>,
    #[serde(default)]
    pub daily_request_limit: Option<u64>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            routing: RoutingConfig::default(),
            policy: PolicyConfig::default(),
            providers: default_providers(),
        }
    }
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            adaptive_team: true,
            review_risky_tasks: true,
            cooldown_seconds: 300,
            provider_policy: ProviderPolicy::default(),
        }
    }
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            require_launch_approval: true,
            require_integration_approval: true,
            allow_network_tools: false,
        }
    }
}

fn default_true() -> bool {
    true
}
fn default_cooldown() -> u64 {
    300
}

impl Config {
    pub fn dir() -> Result<PathBuf> {
        let base = dirs::config_dir().context("cannot determine config directory")?;
        Ok(base.join("ducky"))
    }

    pub fn path() -> Result<PathBuf> {
        Ok(Self::dir()?.join("config.toml"))
    }

    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let input =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&input).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn init() -> Result<PathBuf> {
        let path = Self::path()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        if !path.exists() {
            fs::write(&path, toml::to_string_pretty(&Self::default())?)?;
        }
        Ok(path)
    }
}

fn default_providers() -> BTreeMap<ProviderId, ProviderConfig> {
    use ProviderId::*;
    [
        (
            Claude,
            ProviderConfig {
                enabled: true,
                command: "claude".into(),
                args: vec![
                    "-p".into(),
                    "{prompt}".into(),
                    "--output-format".into(),
                    "stream-json".into(),
                    "--verbose".into(),
                ],
                review_args: vec![],
                strengths: vec!["analysis".into(), "review".into(), "large-context".into()],
                daily_request_limit: None,
            },
        ),
        (
            Codex,
            ProviderConfig {
                enabled: true,
                command: "codex".into(),
                args: vec![
                    "exec".into(),
                    "--json".into(),
                    "--sandbox".into(),
                    "workspace-write".into(),
                    "{prompt}".into(),
                ],
                review_args: vec!["review".into(), "--uncommitted".into()],
                strengths: vec!["implementation".into(), "debugging".into(), "review".into()],
                daily_request_limit: None,
            },
        ),
        (
            Gemini,
            ProviderConfig {
                enabled: true,
                command: "gemini".into(),
                args: vec![
                    "-p".into(),
                    "{prompt}".into(),
                    "--output-format".into(),
                    "stream-json".into(),
                ],
                review_args: vec![],
                strengths: vec![
                    "research".into(),
                    "multimodal".into(),
                    "large-context".into(),
                ],
                daily_request_limit: Some(1500),
            },
        ),
        (
            Mistral,
            ProviderConfig {
                enabled: true,
                command: "vibe".into(),
                // Without `--output streaming` Vibe prints for a human, and its
                // tool calls and reasoning cannot be told apart from its answer.
                args: vec![
                    "--prompt".into(),
                    "{prompt}".into(),
                    "--output".into(),
                    "streaming".into(),
                ],
                review_args: vec![],
                strengths: vec!["implementation".into(), "fast".into()],
                daily_request_limit: None,
            },
        ),
    ]
    .into_iter()
    .collect()
}
