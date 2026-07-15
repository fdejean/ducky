//! Slash commands: the registry, completion, and what each one does.

use super::*;

pub(super) const COMMANDS: &[(&str, &str)] = &[
    ("/status", "Open the session and provider panel"),
    ("/stats", "Open all-time local activity statistics"),
    ("/usage", "Open the panel on observed usage"),
    ("/config", "Open the panel on configuration"),
    ("/use", "Choose auto or one provider"),
    ("/model", "Choose auto or a concrete model"),
    ("/tier", "Choose Frontier, Balanced, or Fast"),
    (
        "/routing",
        "Set the quota policy for automatic provider choice",
    ),
    ("/agents", "Enable, disable, or inspect sub-agents"),
    ("/review", "Have a second provider check this work"),
    (
        "/trust",
        "Allow providers to edit this directory without git",
    ),
    ("/resume", "Restore a past chat from any provider"),
    ("/session", "Resume this chat in its provider CLI"),
    ("/details", "Toggle raw provider events"),
    ("/new", "Start a new conversation"),
    ("/help", "Show commands and keys"),
    ("/quit", "Exit Ducky"),
];

/// The keys that do something no slash command does. `/help` lists them beneath
/// the commands.
pub(super) const KEYS: &[(&str, &str)] = &[
    ("Shift+Tab", "Cycle how much a turn may do without asking"),
    ("Tab", "Complete the command being typed"),
    ("Ctrl+O", "Open the latest chat in its provider CLI"),
    ("Esc", "Clear the composer, or stop the running turn"),
    ("Ctrl+C", "Exit Ducky"),
];
#[derive(Clone)]
pub(super) struct Suggestion {
    pub(super) value: String,
    pub(super) description: String,
}

pub(super) fn parse_percent(value: &str) -> Result<Option<f64>, String> {
    if matches!(value.trim().to_ascii_lowercase().as_str(), "none" | "off") {
        return Ok(None);
    }
    match value.trim_end_matches('%').parse::<f64>() {
        Ok(limit) if (0.0..=100.0).contains(&limit) => Ok(Some(limit)),
        _ => Err(format!(
            "{value:?} is not a quota limit between 0 and 100, or none"
        )),
    }
}

pub(super) fn parse_providers(values: &[&str]) -> Result<Vec<ProviderId>, String> {
    values
        .iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse::<ProviderId>()
                .map_err(|error| error.to_string())
        })
        .collect()
}

pub(super) fn provider_list(providers: &[ProviderId], empty: &str) -> String {
    if providers.is_empty() {
        return empty.to_owned();
    }
    providers
        .iter()
        .map(ProviderId::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
impl<'a> App<'a> {
    pub(super) async fn command(&mut self, input: &str, terminal: &mut DefaultTerminal) {
        let mut parts = input.split_whitespace();
        let command = parts.next().unwrap_or("");
        match command {
            "/quit" | "/exit" | "/q" => self.quit = true,
            "/new" | "/clear" => {
                // The conversation that was being had is already saved, and is
                // still in `/resume`. This starts another one beside it, under
                // the same settings, rather than throwing anything away.
                self.conversation = self.conversation.successor();
                self.entries.clear();
                self.active_provider = None;
                self.active_model = None;
                self.reviewer_model = None;
                self.activity = "Primary: idle  ·  Sub-agents: enabled".into();
                self.status = "new conversation".into();
                self.session_input_tokens = 0;
                self.session_output_tokens = 0;
                self.prepared_session = None;
                // A session detached from the previous conversation ends with it.
                self.detached_session = None;
                self.session_selection = 0;
            }
            "/status" => {
                self.open_panel(Tab::Status);
                self.refresh_status();
            }
            "/stats" => {
                self.reload_usage();
                self.reload_statistics();
                self.open_panel(Tab::Stats);
            }
            "/config" => self.open_panel(Tab::Config),
            "/usage" => match parts.next() {
                // A named provider stays a transcript card; the bare command
                // opens the panel where the same numbers live beside the bars.
                Some(value) => {
                    let provider = value.parse().ok();
                    self.status_card(
                        "Observed usage",
                        usage::format(provider).unwrap_or_else(|e| format!("Unavailable: {e}")),
                    );
                }
                None => {
                    self.reload_usage();
                    self.open_panel(Tab::Usage);
                }
            },
            "/tier" => match parts.next().and_then(|v| v.parse::<ModelTier>().ok()) {
                Some(tier) => {
                    self.conversation.selection = match self.conversation.selection.clone() {
                        SelectionMode::Auto { .. } => SelectionMode::Auto { tier },
                        SelectionMode::Provider { provider, .. } => {
                            SelectionMode::Provider { provider, tier }
                        }
                        SelectionMode::Model { provider, .. } => {
                            SelectionMode::Provider { provider, tier }
                        }
                    };
                    self.status = format!("tier set to {tier}");
                }
                None => self.status_card(
                    "Tier",
                    format!(
                        "Current: {}\n{}",
                        self.conversation.selection
                            .tier()
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| "direct model".into()),
                        choose_one_of("", ModelTier::ALL)
                    ),
                ),
            },
            "/use" => match parts.next() {
                Some("auto") | None => {
                    let tier = self.conversation.selection.tier().unwrap_or_default();
                    self.conversation.selection = SelectionMode::Auto { tier };
                    self.status = "automatic provider routing".into();
                }
                Some(value) => match value.parse() {
                    Ok(provider) => {
                        let tier = self.conversation.selection.tier().unwrap_or_default();
                        self.conversation.selection = SelectionMode::Provider { provider, tier };
                        self.status = format!("provider locked to {provider}");
                    }
                    Err(_) => self.status_card("Provider", choose_one_of("auto", ProviderId::ALL)),
                },
            },
            "/auto" => {
                let tier = self.conversation.selection.tier().unwrap_or_default();
                self.conversation.selection = SelectionMode::Auto { tier };
                self.status = "automatic routing".into();
            }
            "/model" => match parts.next() {
                None => self.status_card(
                    "Model",
                    format!(
                        "Current: {}\nUse /model auto or /model provider/model-id.",
                        self.selection_label()
                    ),
                ),
                Some("auto") => {
                    let tier = self.conversation.selection.tier().unwrap_or_default();
                    self.conversation.selection = SelectionMode::Auto { tier };
                    self.status = "automatic model selection".into();
                }
                Some(value) => match self.parse_model(value) {
                    Some((provider, id)) => {
                        self.conversation.selection = SelectionMode::Model {
                            provider,
                            model_id: id.clone(),
                        };
                        self.status = format!("model locked to {provider}/{id}");
                    }
                    None => self
                        .status_card("Model", "Unknown model. Type /model and use Tab to browse."),
                },
            },
            // Ask the same question the providers raise, so an answer can be
            // given or revised on purpose rather than only when something is
            // blocked.
            "/trust" => match self.trust_question() {
                Some(request) => self.open_trust_dialog(request, None),
                None => self.status_card(
                    "Nothing to trust here",
                    format!(
                        "git tracks this directory and every provider already runs here normally, so an agent's edits stay recoverable.\n\n  {}",
                        self.cwd.display()
                    ),
                ),
            },
            "/agents" => match parts.next() {
                Some("on") | Some("auto") => {
                    self.conversation.subagents = true;
                    self.status = "adaptive sub-agents enabled".into();
                }
                Some("off") => {
                    self.conversation.subagents = false;
                    self.status = "sub-agents disabled".into();
                }
                _ => self.open_panel(Tab::Agents),
            },
            // Bare `/review` is the common case — "check this one" — so it turns
            // review on rather than opening a card the user then has to act on.
            "/review" => match parts.next().map_or(Ok(ReviewMode::Always), str::parse) {
                Ok(mode) => {
                    self.conversation.review = mode;
                    self.status = match mode {
                        ReviewMode::Always => {
                            "a second provider will review each answer".into()
                        }
                        ReviewMode::Never => "review off".into(),
                        ReviewMode::Auto => "review when the task looks risky".into(),
                    };
                }
                Err(()) => self.status_card("Review", choose_one_of("", ReviewMode::ALL)),
            },
            "/session" | "/enter" => {
                let requested = match parts.next() {
                    Some(value) => match value.parse() {
                        Ok(provider) => Some(provider),
                        Err(_) => {
                            self.status_card("Native session", choose_one_of("", ProviderId::ALL));
                            return;
                        }
                    },
                    None => None,
                };
                self.open_latest_session(requested, terminal).await;
            }
            "/resume" => match parts.next().map(str::parse::<ProviderId>) {
                Some(Ok(provider)) => self.open_resume_picker(Some(provider)),
                Some(Err(_)) => self.status_card(
                    "Restore a chat",
                    "Choose claude, codex, gemini, or mistral, or run /resume for every provider.",
                ),
                None => self.open_resume_picker(None),
            },
            "/routing" => self.routing_command(parts.collect::<Vec<_>>().as_slice()),
            "/details" => {
                self.details = !self.details;
                self.status = format!(
                    "protocol details {}",
                    if self.details { "shown" } else { "hidden" }
                );
            }
            "/help" => self.status_card(
                "Commands",
                format!(
                    "{}\n\n{}",
                    COMMANDS
                        .iter()
                        .map(|(n, d)| format!("{n:<12} {d}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    KEYS.iter()
                        .map(|(k, d)| format!("{k:<12} {d}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
            ),
            _ => self.status_card(
                "Unknown command",
                format!("{command}\nType / to browse available commands."),
            ),
        }
    }

    /// `/routing` inspects or overrides the provider-selection policy for this
    /// session. The configured policy in `config.toml` stays the default.
    pub(super) fn routing_command(&mut self, args: &[&str]) {
        let policy = self.orchestrator.provider_policy();
        let updated = match args {
            [] => {
                self.status_card("Routing policy", self.routing_report(&policy));
                return;
            }
            ["reset"] | ["auto"] => {
                self.orchestrator.set_provider_policy(None);
                self.status = format!(
                    "routing policy restored to {}",
                    self.orchestrator.provider_policy().strategy
                );
                return;
            }
            ["limit", value] => match parse_percent(value) {
                Ok(limit) => ProviderPolicy {
                    max_quota_used_percent: limit,
                    ..policy
                },
                Err(error) => {
                    self.status = error;
                    return;
                }
            },
            ["prefer", rest @ ..] => match parse_providers(rest) {
                Ok(prefer) => ProviderPolicy { prefer, ..policy },
                Err(error) => {
                    self.status = error;
                    return;
                }
            },
            ["avoid", rest @ ..] => match parse_providers(rest) {
                Ok(avoid) => ProviderPolicy { avoid, ..policy },
                Err(error) => {
                    self.status = error;
                    return;
                }
            },
            ["unknown", value] => match value.parse::<UnknownQuota>() {
                Ok(unknown_quota) => ProviderPolicy {
                    unknown_quota,
                    ..policy
                },
                Err(error) => {
                    self.status = error.to_string();
                    return;
                }
            },
            [value] => match value.parse::<RoutingStrategy>() {
                Ok(strategy) => ProviderPolicy { strategy, ..policy },
                Err(error) => {
                    self.status = error.to_string();
                    return;
                }
            },
            _ => {
                self.status =
                    "usage: /routing [capability|quota-aware|preserve-quota|closest-reset|limit <pct>|prefer <providers>|avoid <providers>|unknown <assumption>|reset]"
                        .into();
                return;
            }
        };
        self.status = format!("routing policy: {}", updated.summary());
        self.orchestrator.set_provider_policy(Some(updated));
    }

    /// The policy plus the quota it is currently working from, so the numbers
    /// behind a routing decision are visible.
    pub(super) fn routing_report(&self, policy: &ProviderPolicy) -> String {
        let mut lines = vec![
            format!("Strategy         {}", policy.strategy),
            format!(
                "Quota limit      {}",
                policy
                    .max_quota_used_percent
                    .map_or_else(|| "none".into(), |limit| format!("{limit:.0}% used"))
            ),
            format!("Unknown quota    {}", policy.unknown_quota),
            format!(
                "Prefer           {}",
                provider_list(&policy.prefer, "no preference")
            ),
            format!("Avoid            {}", provider_list(&policy.avoid, "none")),
        ];
        if !policy.tier_providers.is_empty() {
            for (tier, providers) in &policy.tier_providers {
                lines.push(format!(
                    "{:<17}{}",
                    format!("{tier} tier"),
                    provider_list(providers, "none")
                ));
            }
        }
        lines.push(String::new());
        let quota = self.orchestrator.quota_snapshot();
        lines.push("Quota in routing".into());
        let now = chrono::Utc::now().timestamp();
        for provider in ProviderId::ALL {
            let used = quota
                .used_percent(provider)
                .map_or_else(|| "unknown".into(), |used| format!("{used:.0}% used"));
            let resets = quota.resets_at(provider).map_or_else(String::new, |at| {
                let minutes = (at - now).max(0) / 60;
                if minutes < 60 {
                    format!(", resets in {minutes}m")
                } else {
                    format!(", resets in {}h{:02}m", minutes / 60, minutes % 60)
                }
            });
            lines.push(format!("  {provider:<14}{used}{resets}"));
        }
        lines.push(String::new());
        lines.push(
            "A /use or /model lock always wins; the policy only shapes automatic routing.".into(),
        );
        lines.join("\n")
    }

    pub(super) fn open_panel(&mut self, tab: Tab) {
        match self.panel.as_mut() {
            Some(panel) => panel.select(tab),
            None => self.panel = Some(Panel::new(tab)),
        }
    }
    pub(super) fn parse_model(&self, value: &str) -> Option<(ProviderId, String)> {
        if let Some((provider, id)) = value.split_once('/') {
            Some((provider.parse().ok()?, id.into()))
        } else {
            let matches = ProviderId::ALL
                .into_iter()
                .filter_map(|p| {
                    self.catalog
                        .resolve_direct(p, value)
                        .map(|m| (p, m.id.clone()))
                })
                .collect::<Vec<_>>();
            (matches.len() == 1).then(|| matches[0].clone())
        }
    }
    pub(super) fn suggestions(&self) -> Vec<Suggestion> {
        let input = self.input.trim_start();
        if !input.starts_with('/') {
            return vec![];
        }
        let mut parts = input.splitn(2, ' ');
        let command = parts.next().unwrap_or("");
        let arg = parts.next();
        if arg.is_none() {
            return COMMANDS
                .iter()
                .filter(|(name, _)| name.starts_with(command))
                .map(|(name, desc)| Suggestion {
                    value: (*name).into(),
                    description: (*desc).into(),
                })
                .collect();
        }
        let prefix = arg.unwrap_or("").trim();
        match command {
            // `auto` is routing's own choice; the rest are exactly the providers.
            "/use" => std::iter::once("auto")
                .chain(ProviderId::ALL.into_iter().map(ProviderId::as_str))
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("{command} {v}"),
                    description: "Provider selection".into(),
                })
                .collect(),
            "/session" => ProviderId::ALL
                .into_iter()
                .map(|provider| provider.to_string())
                .filter(|provider| provider.starts_with(prefix))
                .map(|provider| Suggestion {
                    value: format!("/session {provider}"),
                    description: "Resume the latest matching Ducky chat".into(),
                })
                .collect(),
            "/resume" => ProviderId::ALL
                .into_iter()
                .map(|provider| provider.to_string())
                .filter(|provider| provider.starts_with(prefix))
                .map(|provider| Suggestion {
                    value: format!("/resume {provider}"),
                    description: "Restore a stored chat from this provider".into(),
                })
                .collect(),
            "/tier" => ModelTier::ALL
                .into_iter()
                .map(ModelTier::as_str)
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("/tier {v}"),
                    description: "Model capability tier".into(),
                })
                .collect(),
            "/agents" => ["auto", "on", "off"]
                .into_iter()
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("/agents {v}"),
                    description: "Sub-agent policy".into(),
                })
                .collect(),
            "/review" => ReviewMode::ALL
                .into_iter()
                .map(ReviewMode::as_str)
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("/review {v}"),
                    description: "Independent review".into(),
                })
                .collect(),
            "/usage" => ProviderId::ALL
                .into_iter()
                .map(|p| p.to_string())
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("/usage {v}"),
                    description: "Provider usage".into(),
                })
                .collect(),
            "/model" => std::iter::once(Suggestion {
                value: "/model auto".into(),
                description: "Automatic model selection".into(),
            })
            .chain(ProviderId::ALL.into_iter().flat_map(|p| {
                self.catalog.entries(p).iter().map(move |m| Suggestion {
                    value: format!("/model {p}/{}", m.id),
                    description: format!("{} · {}", m.tier, m.display_name),
                })
            }))
            .filter(|s| {
                s.value
                    .strip_prefix("/model ")
                    .unwrap_or("")
                    .starts_with(prefix)
            })
            .collect(),
            _ => vec![],
        }
    }
    pub(super) fn apply_completion(&mut self, suggestions: &[Suggestion]) {
        if let Some(item) =
            suggestions.get(self.completion.min(suggestions.len().saturating_sub(1)))
        {
            self.input = item.value.clone();
            if matches!(
                item.value.as_str(),
                "/use" | "/model" | "/tier" | "/agents" | "/usage" | "/session"
            ) {
                self.input.push(' ')
            }
            self.cursor = self.input.chars().count();
            self.completion = 0;
        }
    }
    pub(super) fn is_complete_command(&self) -> bool {
        COMMANDS.iter().any(|(name, _)| *name == self.input.trim()) || self.input.contains(' ')
    }
    pub(super) fn status_card(&mut self, title: impl Into<String>, body: impl Into<String>) {
        let title = title.into();
        let body = body.into();
        self.entries.push(Entry::Status(format!("{title}\n{body}")));
        self.scroll = ScrollState::Follow;
    }
}

/// `Choose auto, claude, codex, gemini, or mistral.`
///
/// Built from the enum rather than written out, so a new provider or tier cannot
/// leave a stale hint behind in a help message. `extra` is a non-enum choice the
/// command also accepts, such as `auto`; pass `""` for none.
fn choose_one_of<T: std::fmt::Display, const N: usize>(extra: &str, options: [T; N]) -> String {
    let mut words: Vec<String> = Vec::with_capacity(N + 1);
    if !extra.is_empty() {
        words.push(extra.to_owned());
    }
    words.extend(options.iter().map(T::to_string));
    match words.split_last() {
        Some((last, [])) => format!("Choose {last}."),
        Some((last, rest)) => format!("Choose {}, or {last}.", rest.join(", ")),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_registry_contains_required_pages() {
        for name in [
            "/status", "/stats", "/usage", "/config", "/use", "/model", "/tier", "/agents",
            "/session",
        ] {
            assert!(COMMANDS.iter().any(|(value, _)| *value == name));
        }
    }

    /// The old `/provider` lock sat one letter from the `/providers` panel, and
    /// `/agent` one letter from `/agents`, so a plural typo silently dropped the
    /// argument and left routing on auto. No command may share a prefix with
    /// another that takes a different argument.
    #[test]
    fn no_command_is_a_prefix_of_another() {
        for (name, _) in COMMANDS {
            for (other, _) in COMMANDS {
                assert!(
                    name == other || !other.starts_with(name),
                    "{other} shadows {name} in prefix completion"
                );
            }
        }
    }
}
