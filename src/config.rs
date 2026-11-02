//! The `config.toml` Ducky loads at startup.
//!
//! The defaults here are the command lines each provider CLI is invoked with,
//! and they are the one place a provider's non-interactive invocation is
//! spelled out. A provider whose output Ducky cannot parse is a provider
//! configured with the wrong `--output` flag; see [`crate::transcode`].

use crate::{
    provider::ProviderId,
    routing::{TaskKind, policy::ProviderPolicy},
    ui::theme::Appearance,
    worktree::WorktreeBase,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub interface: InterfaceConfig,
    #[serde(default)]
    pub routing: RoutingConfig,
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default = "default_providers")]
    pub providers: BTreeMap<ProviderId, ProviderConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterfaceConfig {
    /// `dark` or `light`, to match the terminal it is drawn in.
    #[serde(default)]
    pub appearance: Appearance,
    /// Ask the terminal to raise a notification when a long turn ends.
    #[serde(default = "default_true")]
    pub notify: bool,
    /// Whether anything moves on its own.
    ///
    /// Off, the startup duck and spinner hold still and a running turn repaints once a second
    /// rather than ten times. Two people want this and neither is being fussy:
    /// a slow terminal — or a slow link — is repainting a whole transcript at
    /// 10Hz to move one braille dot, and a screen reader announces every one of
    /// those repaints.
    #[serde(default = "default_true")]
    pub animations: bool,
    /// Where a new session worktree starts. `default` is the repository's
    /// default branch. `current` is the branch checked out where Ducky was
    /// started.
    #[serde(default)]
    pub worktree_base: WorktreeBase,
}

impl Default for InterfaceConfig {
    fn default() -> Self {
        Self {
            appearance: Appearance::default(),
            notify: true,
            animations: true,
            worktree_base: WorktreeBase::default(),
        }
    }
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

/// The questions `ducky run` asks before it spends a request or touches the
/// primary checkout. See [`crate::confirm`].
///
/// A setting here is one the code reads. Two that shipped for a while were
/// not — `allow_network_tools` and `providers.<id>.daily_request_limit` were
/// parsed, shown in `/config`, and consulted by nothing — and a knob that turns
/// nothing is worse than no knob, because the person who set it believes it
/// held. Both are gone; [`Config::load`] says so once to anyone whose file
/// still has them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyConfig {
    #[serde(default = "default_true")]
    pub require_launch_approval: bool,
    #[serde(default = "default_true")]
    pub require_integration_approval: bool,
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
}

impl Default for Config {
    fn default() -> Self {
        Self {
            interface: InterfaceConfig::default(),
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
        let (config, notices) =
            Self::parse_saved(&input).with_context(|| format!("parsing {}", path.display()))?;
        for notice in notices {
            eprintln!("Ducky config: {notice} ({} is unchanged)", path.display());
        }
        config
            .validate()
            .with_context(|| format!("in {}", path.display()))?;
        Ok(config)
    }

    /// Migrate only defaults shipped by older Ducky releases. Unknown provider
    /// names and other invalid strengths still fail with their normal errors.
    fn parse_saved(input: &str) -> Result<(Self, Vec<&'static str>)> {
        let mut value: toml::Value = toml::from_str(input)?;
        let mut notices = Vec::new();
        if let Some(strengths) = value
            .get_mut("providers")
            .and_then(|providers| providers.get_mut("mistral"))
            .and_then(|provider| provider.get_mut("strengths"))
            .and_then(toml::Value::as_array_mut)
            && strengths
                .iter()
                .any(|strength| strength.as_str() == Some("fast"))
        {
            strengths.retain(|strength| strength.as_str() != Some("fast"));
            notices.push(
                "removing the obsolete Mistral `fast` strength; choose speed with the Fast tier",
            );
        }
        if let Some(review_args) = value
            .get_mut("providers")
            .and_then(|providers| providers.get_mut("codex"))
            .and_then(|provider| provider.get_mut("review_args"))
            .and_then(toml::Value::as_array_mut)
            && review_args
                .iter()
                .map(toml::Value::as_str)
                .eq([Some("review"), Some("--uncommitted")])
        {
            review_args.clear();
            notices.push(
                "removing the obsolete Codex `review --uncommitted` review_args; reviews now use the standard JSON exec stream",
            );
        }
        // Settings that were parsed and never read. Serde would drop them without
        // a word, which is how they went unnoticed as settings; the person who
        // set one is told that it never did anything, once, so they can take it
        // out rather than go on relying on it.
        if value
            .get("policy")
            .and_then(|policy| policy.get("allow_network_tools"))
            .is_some()
        {
            notices.push(
                "ignoring `policy.allow_network_tools`: Ducky never enforced it and the setting has been removed; a provider's network access is governed by its own sandbox",
            );
        }
        if value
            .get("providers")
            .and_then(toml::Value::as_table)
            .is_some_and(|providers| {
                providers
                    .values()
                    .any(|provider| provider.get("daily_request_limit").is_some())
            })
        {
            notices.push(
                "ignoring `providers.*.daily_request_limit`: Ducky never enforced it and the setting has been removed; routing is bounded by `routing.provider_policy` instead",
            );
        }
        let mut config: Self = value.try_into()?;
        // Older saved configurations name every provider explicitly. Introduce
        // the new CLI without replacing a user's disabled or customized entry.
        for id in [ProviderId::OpenCode, ProviderId::Cursor] {
            if let std::collections::btree_map::Entry::Vacant(entry) = config.providers.entry(id) {
                entry.insert(
                    default_providers()
                        .remove(&id)
                        .expect("built-in provider ships a default"),
                );
            }
        }
        Ok((config, notices))
    }

    /// Checks what parses cleanly but cannot work.
    ///
    /// A `strengths` word is matched against [`TaskKind::strength`] by string
    /// equality, so one outside that vocabulary is not a parse error — the
    /// provider simply never scores for the task the user was trying to hand it.
    /// That is worth refusing to start over: the setting did nothing, it did it
    /// quietly, and a strength match outweighs every other routing signal, so the
    /// silent failure is the reverse of what was asked for. Ducky shipped exactly
    /// this typo itself once (`"fast"`, a tier word), and nothing noticed.
    fn validate(&self) -> Result<()> {
        for (id, provider) in &self.providers {
            for strength in &provider.strengths {
                if !TaskKind::is_known_strength(strength) {
                    bail!(
                        "provider `{id}` claims the strength `{strength}`, which no task maps to, so it can never match.\nKnown strengths: {}",
                        TaskKind::ALL.map(TaskKind::strength).join(", ")
                    );
                }
            }
        }
        Ok(())
    }

    pub fn init() -> Result<PathBuf> {
        let path = Self::path()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        if !path.exists() {
            fs::write(&path, toml::to_string_pretty(&Self::default())?)
                .with_context(|| format!("writing {}", path.display()))?;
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
                review_args: vec![],
                strengths: vec!["implementation".into(), "debugging".into(), "review".into()],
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
                // "fast" was a `ModelTier` word, not a `TaskKind` one: it never
                // matched a task and scored Mistral nothing. Tier is chosen by
                // `/tier`, not by claiming it as a strength.
                strengths: vec!["implementation".into()],
            },
        ),
        (
            OpenCode,
            ProviderConfig {
                enabled: true,
                command: "opencode".into(),
                args: vec![
                    "run".into(),
                    "--standalone".into(),
                    "--format".into(),
                    "json".into(),
                    "{prompt}".into(),
                ],
                review_args: vec![],
                strengths: vec!["implementation".into(), "debugging".into(), "review".into()],
            },
        ),
        (
            Cursor,
            ProviderConfig {
                enabled: true,
                command: "cursor-agent".into(),
                args: vec![
                    "--print".into(),
                    "--output-format".into(),
                    "stream-json".into(),
                    "--stream-partial-output".into(),
                    "{prompt}".into(),
                ],
                review_args: vec![],
                strengths: vec!["implementation".into(), "debugging".into(), "review".into()],
            },
        ),
    ]
    .into_iter()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::TaskKind;

    /// `strengths` is matched against [`TaskKind::strength`] by string equality,
    /// so a typo is not an error — the provider just silently never scores for
    /// that task. Nothing else would catch it, so the shipped defaults are
    /// checked here.
    #[test]
    fn shipped_strengths_are_words_the_router_understands() {
        for (id, provider) in default_providers() {
            for strength in &provider.strengths {
                assert!(
                    TaskKind::is_known_strength(strength),
                    "{id} claims the strength {strength:?}, which no task maps to"
                );
            }
        }
        Config::default()
            .validate()
            .expect("the shipped config must pass the check a user's config is held to");
    }

    /// The rule the shipped defaults are held to is only worth having if a user's
    /// config is held to it too. A strength the router cannot match is inert, and
    /// an inert setting that never says so is indistinguishable from a working
    /// one until the routing goes quietly wrong.
    #[test]
    fn a_strength_no_task_maps_to_is_refused_rather_than_ignored() {
        let config: Config =
            toml::from_str("[providers.claude]\ncommand = \"claude\"\nstrengths = [\"fast\"]\n")
                .expect("an unknown strength is a valid string, so it parses");

        let error = config
            .validate()
            .expect_err("`fast` is a tier, not a task: it can never match")
            .to_string();

        assert!(
            error.contains("claude") && error.contains("fast"),
            "the user is told which provider and which word: {error}"
        );
        assert!(
            error.contains("implementation") && error.contains("large-context"),
            "the user is told what the accepted words are: {error}"
        );
    }

    #[test]
    fn saved_legacy_defaults_migrate_without_accepting_typos() {
        let (config, notices) = Config::parse_saved(
            "[providers.mistral]\ncommand = 'vibe'\nstrengths = ['implementation', 'fast']\n",
        )
        .unwrap();
        config.validate().unwrap();
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("obsolete Mistral"))
        );
        assert_eq!(
            config.providers[&ProviderId::Mistral].strengths,
            ["implementation"]
        );
        assert!(Config::parse_saved("[providers.claudd]\ncommand = 'claude'").is_err());
        let (config, _) =
            Config::parse_saved("[providers.mistral]\ncommand = 'vibe'\nstrengths = ['fats']")
                .unwrap();
        assert!(config.validate().is_err());
    }

    #[test]
    fn codex_default_and_saved_legacy_review_args_use_standard_json_exec_stream() {
        assert!(
            default_providers()[&ProviderId::Codex]
                .review_args
                .is_empty()
        );

        let (config, notices) = Config::parse_saved(
            "[providers.codex]\ncommand = 'codex'\nreview_args = ['review', '--uncommitted']\n",
        )
        .unwrap();
        assert!(config.providers[&ProviderId::Codex].review_args.is_empty());
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("obsolete Codex `review --uncommitted` review_args"))
        );

        let (custom, notices) = Config::parse_saved(
            "[providers.codex]\ncommand = 'codex'\nreview_args = ['exec', '--json', '{prompt}']\n",
        )
        .unwrap();
        assert_eq!(
            custom.providers[&ProviderId::Codex].review_args,
            ["exec", "--json", "{prompt}"]
        );
        assert!(notices.is_empty());
    }

    /// `General`'s strength word is `analysis`, not `general` — the one task
    /// whose word is not its own name, and so the one a user is most likely to
    /// guess wrong.
    #[test]
    fn every_word_the_router_matches_is_a_word_the_config_accepts() {
        for task in TaskKind::ALL {
            let config = Config {
                providers: [(
                    ProviderId::Claude,
                    ProviderConfig {
                        strengths: vec![task.strength().into()],
                        ..default_providers()[&ProviderId::Claude].clone()
                    },
                )]
                .into_iter()
                .collect(),
                ..Config::default()
            };
            assert!(
                config.validate().is_ok(),
                "{task:?} scores on the word {:?}, so a config claiming it must load",
                task.strength()
            );
        }
    }

    /// The appearance is spelled `dark`/`light` in TOML rather than in Rust's
    /// casing, and a `config.toml` written before the section existed has to go
    /// on loading.
    /// Every interface preference defaults to the thing that was true before it
    /// existed, so a config written yesterday means the same today.
    #[test]
    fn interface_preferences_predate_their_own_keys() {
        let existing: Config = toml::from_str("[interface]\nappearance = \"light\"\n").unwrap();
        assert!(existing.interface.animations, "animations were always on");
        assert!(existing.interface.notify);
        assert_eq!(
            existing.interface.worktree_base,
            WorktreeBase::DefaultBranch,
            "a config written before the setting starts worktrees from the default branch"
        );

        let off: Config = toml::from_str("[interface]\nanimations = false\n").unwrap();
        assert!(!off.interface.animations);
    }

    #[test]
    fn appearance_round_trips_and_predates_its_own_section() {
        let written = toml::to_string(&Config::default()).unwrap();
        assert!(
            written.contains("appearance = \"dark\""),
            "default config should spell out its appearance: {written}"
        );

        let light: Config = toml::from_str("[interface]\nappearance = \"light\"\n").unwrap();
        assert_eq!(light.interface.appearance, Appearance::Light);

        let existing: Config =
            toml::from_str("[policy]\nrequire_integration_approval = false\n").unwrap();
        assert_eq!(existing.interface.appearance, Appearance::Dark);
        assert!(
            existing.interface.notify,
            "a config written before the switch existed still notifies"
        );
    }

    /// A setting nothing reads is removed rather than left to reassure. A file
    /// that still carries one goes on loading — the rest of it is fine — and its
    /// owner is told, once, that the knob never turned anything.
    #[test]
    fn settings_that_never_did_anything_are_named_rather_than_silently_dropped() {
        let (config, notices) = Config::parse_saved(
            "[policy]\nallow_network_tools = false\n\n[providers.codex]\ncommand = 'codex'\ndaily_request_limit = 40\n",
        )
        .unwrap();
        assert_eq!(config.providers[&ProviderId::Codex].command, "codex");
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("allow_network_tools")
                    && notice.contains("never enforced")),
            "{notices:?}"
        );
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("daily_request_limit")
                    && notice.contains("never enforced")),
            "{notices:?}"
        );
        let written = toml::to_string(&Config::default()).unwrap();
        assert!(
            !written.contains("allow_network_tools") && !written.contains("daily_request_limit"),
            "a fresh config must not offer a setting that does nothing: {written}"
        );
    }

    /// `#[serde(default = ...)]` and `Default` are two separate answers to the
    /// same question, and nothing makes them agree. A config loaded from an
    /// empty file must match one built in code, or Ducky behaves differently
    /// depending on which way it was made.
    #[test]
    fn an_absent_config_and_a_default_one_are_the_same_config() {
        let loaded: Config = toml::from_str("").unwrap();
        let built = Config::default();
        assert_eq!(loaded.interface.notify, built.interface.notify);
        assert_eq!(loaded.interface.appearance, built.interface.appearance);
    }

    #[test]
    fn saved_configs_gain_opencode_without_overwriting_explicit_settings() {
        let (old, notices) = Config::parse_saved("[providers.claude]\ncommand = 'claude'").unwrap();
        assert_eq!(old.providers[&ProviderId::OpenCode].command, "opencode");
        assert!(
            notices.is_empty(),
            "new provider defaults should not warn on every launch"
        );
        let (custom, notices) = Config::parse_saved(
            "[providers.opencode]\ncommand = 'custom-opencode'\nenabled = false",
        )
        .unwrap();
        assert_eq!(
            custom.providers[&ProviderId::OpenCode].command,
            "custom-opencode"
        );
        assert!(!custom.providers[&ProviderId::OpenCode].enabled);
        assert!(notices.is_empty());
    }

    #[test]
    fn saved_configs_gain_cursor_quietly_without_replacing_disabled_entries() {
        let (old, notices) = Config::parse_saved("[providers.claude]\ncommand='claude'").unwrap();
        assert_eq!(old.providers[&ProviderId::Cursor].command, "cursor-agent");
        assert!(notices.is_empty());
        let (custom, _) =
            Config::parse_saved("[providers.cursor]\ncommand='custom-cursor'\nenabled=false")
                .unwrap();
        assert_eq!(
            custom.providers[&ProviderId::Cursor].command,
            "custom-cursor"
        );
        assert!(!custom.providers[&ProviderId::Cursor].enabled);
    }

    /// Every provider Ducky knows about needs an invocation, or it can never run.
    #[test]
    fn every_provider_ships_with_a_command() {
        let providers = default_providers();
        for id in ProviderId::ALL {
            let provider = providers
                .get(&id)
                .unwrap_or_else(|| panic!("{id} has no default configuration"));
            assert!(!provider.command.is_empty(), "{id} has no command");
        }
    }
}
