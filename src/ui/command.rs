//! Slash commands: the registry, completion, and what each one does.

use super::screen::Screen;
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
    (
        "/rewind",
        "Take back what a turn did to your files, or put it back",
    ),
    ("/fork", "Branch a new conversation from before a message"),
    (
        "/rename",
        "Name this conversation something you'll recognise",
    ),
    ("/retry", "Send the last prompt again, here or elsewhere"),
    ("/stash", "Park the draft; Ctrl+Q brings it back"),
    (
        "/copy",
        "Copy selected text, the marked message, or the transcript",
    ),
    ("/export", "Write the conversation to a file"),
    ("/diff", "Review what this conversation changed"),
    (
        "/details",
        "Unfold an agent's thinking, the protocol, or long code",
    ),
    ("/theme", "Switch between the dark and light appearance"),
    ("/timestamps", "Show when each message happened"),
    (
        "/animations",
        "Toggle startup, surface, and spinner animations",
    ),
    ("/new", "Start a new conversation"),
    ("/help", "Show commands and keys"),
    ("/quit", "Exit Ducky"),
];

/// Commands that may execute without interrupting the running provider.
pub(super) fn command_runs_during_turn(input: &str) -> bool {
    matches!(
        input.split_whitespace().next().unwrap_or_default(),
        "/status"
            | "/stats"
            | "/usage"
            | "/config"
            | "/agents"
            | "/details"
            | "/theme"
            | "/timestamps"
            | "/times"
            | "/animations"
            | "/help"
            | "/keys"
            | "/?"
            | "/copy"
            | "/diff"
    )
}

/// The keys that do something no slash command does. `/help` lists them beneath
/// the commands.
pub(super) const KEYS: &[(&str, &str)] = &[
    ("Shift+Tab", "Cycle how much a turn may do without asking"),
    ("F2", "Cycle the effort: Frontier, Balanced, Fast"),
    ("F3", "Focus provider sessions, preserving the draft"),
    ("Tab", "Complete the command or file being typed"),
    (
        "@",
        "Name a file in the prompt, and see that it is really there",
    ),
    ("F1", "Show this list"),
    ("Ctrl+P", "Browse every command, from an empty composer"),
    ("Ctrl+O", "Open the latest chat in its provider CLI"),
    (
        "Mouse drag",
        "Select transcript text; Ctrl+C copies, Esc clears",
    ),
    ("Ctrl+X", "Write the prompt in $VISUAL / $EDITOR"),
    ("Ctrl+Q", "Manage the messages queued behind a running turn"),
    ("Alt+Enter", "Add a line to the prompt without sending it"),
    ("Alt+←/→", "Move the cursor a word at a time"),
    ("Shift+←/→", "Select; add Alt to select a word at a time"),
    ("Ctrl+W", "Delete the word before the cursor"),
    ("Ctrl+K / Ctrl+U", "Delete to the end / start of the line"),
    ("Ctrl+A / Ctrl+E", "Jump to the start / end of the line"),
    ("Ctrl+Z / Ctrl+Y", "Undo / redo the prompt"),
    ("Ctrl+T", "Show a large paste in full, or fold it back up"),
    ("Ctrl+V", "Paste a clipboard image or text into the draft"),
    ("Alt+↑/↓", "Jump to the previous / next message"),
    ("Ctrl+↑/↓", "Scroll the transcript one line"),
    ("PgUp/PgDn", "Scroll the transcript half a screen"),
    (
        "Esc",
        "Dismiss suggestions or panels; otherwise stop the running turn",
    ),
    ("Ctrl+C", "Clear the composer; twice in a row, exit Ducky"),
    ("Ctrl+D", "Exit Ducky, when the composer is empty"),
];
#[derive(Clone)]
pub(super) struct Suggestion {
    pub(super) value: String,
    pub(super) description: String,
}

/// Which of the two things the popup is completing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Completing {
    Commands,
    Files,
}

impl Completing {
    pub(super) fn title(self) -> &'static str {
        match self {
            Completing::Commands => " commands ",
            Completing::Files => " files ",
        }
    }
}

/// What the popup is offering, and what taking one of them replaces.
///
/// The span belongs to the popup rather than to each suggestion because it is a
/// fact about what is being completed, not about the candidates: every item in
/// one list replaces the same characters. A command replaces the whole draft; a
/// mention replaces only its own `@`-token, which is why this exists at all —
/// the draft it sits in is a sentence, and the rest of the sentence has to
/// survive being completed into.
pub(super) struct Completions {
    pub(super) kind: Completing,
    /// The characters of the draft that taking an item replaces.
    pub(super) span: (usize, usize),
    pub(super) items: Vec<Suggestion>,
}

impl Completions {
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.items.len()
    }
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

/// What `/routing` offers while it is being typed.
///
/// The first word is the strategy or a setting (`limit`, `prefer`, `order`).
/// `order`, `prefer`, and `avoid` then offer the providers not already named,
/// so the sequence can be built one name at a time.
fn routing_suggestions(prefix: &str) -> Vec<Suggestion> {
    let tokens: Vec<&str> = prefix.split_whitespace().collect();
    let head = tokens.first().copied().unwrap_or("");
    if matches!(head, "order" | "prefer" | "avoid") {
        let starting_new = tokens.len() == 1 || prefix.ends_with(' ');
        let (named, partial): (&[&str], &str) = if starting_new {
            (&tokens[1..], "")
        } else {
            let last = tokens.len() - 1;
            (&tokens[1..last], tokens[last])
        };
        let chosen: Vec<ProviderId> = named
            .iter()
            .filter_map(|value| value.parse().ok())
            .collect();
        let listed = if named.is_empty() {
            String::new()
        } else {
            format!("{} ", named.join(" "))
        };
        return ProviderId::ALL
            .into_iter()
            .filter(|provider| !chosen.contains(provider) && provider.as_str().starts_with(partial))
            .map(|provider| Suggestion {
                value: format!("/routing {head} {listed}{provider}"),
                description: match head {
                    "order" => "Provider order, first tried first".into(),
                    "avoid" => "Never route here automatically".into(),
                    _ => "Favour this provider".into(),
                },
            })
            .collect();
    }
    if head == "limit" {
        let partial = tokens.get(1).copied().unwrap_or("");
        return ["50", "80", "95", "none"]
            .into_iter()
            .filter(|value| {
                prefix.ends_with(' ') || tokens.len() == 1 || value.starts_with(partial)
            })
            .map(|value| Suggestion {
                value: format!("/routing limit {value}"),
                description: "Skip a provider at or above this usage".into(),
            })
            .collect();
    }
    if head == "unknown" {
        let partial = tokens.get(1).copied().unwrap_or("");
        return ["cautious", "optimistic", "avoid"]
            .into_iter()
            .filter(|value| {
                prefix.ends_with(' ') || tokens.len() == 1 || value.starts_with(partial)
            })
            .map(|value| Suggestion {
                value: format!("/routing unknown {value}"),
                description: "How to treat a provider that reports no quota".into(),
            })
            .collect();
    }
    RoutingStrategy::ALL
        .into_iter()
        .map(|strategy| (strategy.to_string(), strategy.description()))
        .chain([
            ("limit".into(), "Skip a provider past a usage percentage"),
            ("prefer".into(), "Favour providers, most preferred first"),
            (
                "avoid".into(),
                "Never route to these providers automatically",
            ),
            (
                "unknown".into(),
                "How to treat a provider that reports no quota",
            ),
            ("reset".into(), "Restore the configured policy"),
        ])
        .filter(|(name, _)| name.starts_with(head))
        .map(|(name, description)| Suggestion {
            value: format!("/routing {name}"),
            description: description.into(),
        })
        .collect()
}

fn unique_providers(providers: Vec<ProviderId>) -> Vec<ProviderId> {
    let mut unique = Vec::new();
    for provider in providers {
        if !unique.contains(&provider) {
            unique.push(provider);
        }
    }
    unique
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
    pub(super) async fn command(&mut self, input: &str, screen: &mut dyn Screen) {
        let mut parts = input.split_whitespace();
        let command = parts.next().unwrap_or("");
        match command {
            "/quit" | "/exit" | "/q" => self.quit = true,
            "/new" | "/clear" => {
                // The conversation that was being had is already saved, and is
                // still in `/resume`. This starts another one beside it, under
                // the same settings, rather than throwing anything away — except
                // a checkout nothing was ever said in, which is not anything.
                self.discard_unused_worktree().await;
                self.save_conversation();
                self.conversation = self.conversation.successor();
                self.cwd = self.conversation.cwd.clone();
                self.workspace_ready = false;
                self.queued.clear();
                self.files.clear();
                if self.input.is_empty() {
                    self.pastes.clear();
                    self.image_pastes.clear();
                }
                self.checkpoint = None;
                self.changed = None;
                self.focused = None;
                self.transcript_selection.borrow_mut().take();
        self.scroll = ScrollState::Follow;
                self.entries.clear();
                self.active_provider = None;
                self.active_model = None;
                self.reviewer_model = None;
                self.activity = format!("Primary: idle  ·  Sub-agents: {}", if self.conversation.subagents { "enabled" } else { "off" });
                self.status = "new conversation".into();
                self.session_input_tokens = 0;
                self.session_output_tokens = 0;
                self.prepared_session = None;
                // A session detached from the previous conversation ends with it.
                self.detached_session = None;
                self.session_selection = 0;
                self.prepare_workspace().await;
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
                        self.orchestrator
                            .usage_database()
                            .and_then(|ledger| usage::format_at(&ledger, provider))
                            .unwrap_or_else(|e| format!("Unavailable: {e}")),
                    );
                }
                None => {
                    self.reload_usage();
                    self.open_panel(Tab::Usage);
                }
            },
            "/tier" => match parts.next().and_then(|v| v.parse::<ModelTier>().ok()) {
                Some(tier) => self.set_tier(tier),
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
                        "Git metadata is present and providers have the trust they require. Git can only restore files it already tracks.\n\n  {}",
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
                self.open_latest_session(requested, screen).await;
            }
            "/resume" => match parts.next().map(str::parse::<ProviderId>) {
                Some(Ok(provider)) => self.open_resume_picker(Some(provider)),
                Some(Err(_)) => self.status_card(
                    "Restore a chat",
                    format!(
                        "{} Or run /resume for every provider.",
                        choose_one_of("", ProviderId::ALL)
                    ),
                ),
                None => self.open_resume_picker(None),
            },
            "/routing" => self.routing_command(parts.collect::<Vec<_>>().as_slice()),
            // Bare `/details` still means "all of it, or none of it", which is
            // what the single switch did. The halves are for the two different
            // people who want this: one reading an agent's reasoning, one
            // debugging a transport.
            "/details" => {
                match parts.next() {
                    None => self.details = self.details.toggled(),
                    Some("all") => {
                        self.details = Details {
                            thinking: true,
                            protocol: true,
                            code: true,
                        }
                    }
                    Some("off" | "none") => self.details = Details::default(),
                    Some("thinking") => self.details.thinking = !self.details.thinking,
                    Some("protocol") => self.details.protocol = !self.details.protocol,
                    Some("code") => self.details.code = !self.details.code,
                    // A word this does not know is a question, not a toggle:
                    // say what is on and what the words are, and change nothing.
                    Some(_) => {
                        self.status_card(
                            "Details",
                            format!(
                                "Currently: {}\nChoose thinking, protocol, code, all, or off \
                                 — or /details on its own for everything.",
                                self.details.label()
                            ),
                        );
                        return;
                    }
                }
                self.status = format!("details: {}", self.details.label());
            }
            // With two appearances, browsing and flipping are the same gesture,
            // so there is no picker: the bare command is the toggle and the
            // named one is the pick. A third theme would want a list; two do not.
            //
            // For this session only, like `/use` and `/routing`: `config.toml`
            // stays the standing answer, and nothing here writes to it.
            "/theme" => {
                let next = match parts.next() {
                    None => appearance().other(),
                    Some(value) => match value.parse::<Appearance>() {
                        Ok(appearance) => appearance,
                        Err(error) => {
                            self.status_card(
                                "Theme",
                                format!(
                                    "{error}\nCurrently: {}\n{}\n\nThis session only — \
                                     `appearance` in config.toml is the standing answer.",
                                    appearance(),
                                    choose_one_of("", Appearance::ALL)
                                ),
                            );
                            return;
                        }
                    },
                };
                set_appearance(next);
                self.status = format!("theme: {next}");
                self.toast(ToastLevel::Success, format!("Switched to {next}"));
            }
            "/animations" => {
                self.animations = !self.animations;
                self.status = format!(
                    "animations {}",
                    if self.animations { "on" } else { "off" }
                );
                self.toast(
                    ToastLevel::Info,
                    if self.animations {
                        "Animations on"
                    } else {
                        "Animations off — nothing moves on its own"
                    },
                );
            }
            "/timestamps" | "/times" => {
                self.timestamps = !self.timestamps;
                self.status = format!(
                    "timestamps {}",
                    if self.timestamps { "shown" } else { "hidden" }
                );
            }
            // The one thing on this list opencode structurally cannot offer:
            // when a turn fails, send it again *on another subscription*. Ducky
            // is four of them behind one interface, so "it failed" and "try
            // someone else" are one command apart rather than a lost afternoon.
            // The rest of the line, not one word: a name you would recognise
            // tomorrow is a phrase, and `split_whitespace` would keep only its
            // first word.
            "/rename" => {
                let name = input.trim_start_matches("/rename").trim();
                match name {
                    "" => self.status_card(
                        "Rename",
                        format!(
                            "Currently: {}\nUse /rename <name>, or /rename off to go back to \
                             the first prompt.",
                            self.conversation.title()
                        ),
                    ),
                    "off" | "none" => {
                        self.conversation.name = None;
                        self.save_conversation();
                        self.status = "name cleared".into();
                        self.toast(ToastLevel::Info, "Back to the first prompt");
                    }
                    name => {
                        self.conversation.name = Some(name.to_owned());
                        self.save_conversation();
                        self.status = format!("renamed to {name}");
                        self.toast(ToastLevel::Success, format!("Renamed to “{name}”"));
                    }
                }
            }
            "/rewind" => self.rewind_turn().await,
            "/fork" => self.fork_conversation(),
            "/retry" => self.retry(parts.next()),
            "/stash" => self.stash_draft(),
            "/export" => self.export_transcript(parts.next()),
            "/copy" => self.copy_focused_or_transcript(),
            "/diff" => self.open_diff(),
            "/help" | "/keys" | "/?" => self.help_card(),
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
            ["order", rest @ ..] => match parse_providers(rest) {
                Ok(order) if !order.is_empty() => ProviderPolicy {
                    strategy: RoutingStrategy::Order,
                    order: unique_providers(order),
                    ..policy
                },
                Ok(_) => {
                    self.status = "usage: /routing order <providers>".into();
                    return;
                }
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
                    "usage: /routing [smart|order <providers>|capability|quota-aware|preserve-quota|limit <pct>|prefer <providers>|avoid <providers>|unknown <assumption>|reset]"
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
            format!("Order            {}", provider_list(&policy.order, "unset")),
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

    /// Take back what a turn did to the files — or put it back again.
    ///
    /// The marked message (`Alt+↑`) or the last one. The same command both ways:
    /// a rewind is `git apply -R` of the turn's patch and a redo is the same
    /// patch the other way round, so there is one thing to learn and it is
    /// always reversible. The transcript marks a turn that is currently taken
    /// back, which is what makes a toggle readable rather than a guess.
    ///
    /// It reverses **only that turn**. What you wrote afterwards is not its
    /// doing and is not its to undo — and where the two overlap, `git apply`
    /// moves nothing and says so, rather than choosing between you.
    pub(super) async fn rewind_turn(&mut self) {
        let Some((entry, turn)) = self.marked_turn() else {
            return;
        };
        let Some(changes) = self.conversation.turns[turn].changes.clone() else {
            // Two different nothings, and the difference is the whole of what
            // the trust dialog has been warning about.
            let (title, body) = if rewind::available(&self.cwd) {
                (
                    "That turn changed nothing",
                    "git saw no change to a tracked file in this turn, so there is \
                     nothing to take back."
                        .to_owned(),
                )
            } else {
                (
                    "Nothing here can be rewound",
                    format!(
                        "git does not track this directory, so nothing that happens here \
                         can be undone — which is what /trust warns about before a \
                         provider edits anything.\n\n  {}\n\nRun git init to get the \
                         safety net back.",
                        self.cwd.display()
                    ),
                )
            };
            self.status_card(title, body);
            return;
        };

        let reverted = self.conversation.turns[turn].reverted;
        // Reverting a standing turn, or reinstating a reverted one.
        match rewind::apply(&self.cwd, &changes.patch, !reverted).await {
            Ok(()) => {
                self.conversation.turns[turn].reverted = !reverted;
                self.save_conversation();
                self.focused = Some(entry);
                let files = changes.files();
                self.status = if reverted { "reinstated" } else { "rewound" }.into();
                self.status_card(
                    if reverted { "Put back" } else { "Rewound" },
                    rewind_report(&files, &changes.created, reverted),
                );
            }
            // git's own sentence, which names the file and the hunk. Nothing
            // moved: `git apply` is all-or-nothing, which is the only reason
            // this is safe to offer at all.
            Err(error) => {
                self.status = "rewind refused".into();
                self.status_card(
                    "Nothing moved",
                    format!(
                        "{error}\n\nYour own edits overlap what that turn did, so putting \
                         it back would mean choosing between them. Nothing was changed."
                    ),
                );
            }
        }
    }

    /// The turn behind the marked message, or the last one, with the entry it
    /// belongs to. Says why, and returns nothing, when there is no such turn.
    fn marked_turn(&mut self) -> Option<(usize, usize)> {
        let at = self
            .focused
            .filter(|index| matches!(self.entries.get(*index), Some(Entry::User { .. })))
            .or_else(|| {
                self.entries
                    .iter()
                    .rposition(|entry| matches!(entry, Entry::User { .. }))
            })?;
        match &self.entries[at] {
            Entry::User {
                turn: Some(turn), ..
            } => Some((at, *turn)),
            _ => {
                self.status_card(
                    "That turn never happened",
                    "This prompt failed or was cancelled, so no turn was recorded for it \
                     and it changed nothing.",
                );
                None
            }
        }
    }

    /// Rewind to a message and branch a new conversation from before it.
    ///
    /// The marked message (`Alt+↑`, §3.1) or the last prompt. The new
    /// conversation keeps everything *before* it and the original is untouched,
    /// still in `/resume`; the prompt itself comes back to the composer, because
    /// the reason to rewind to it is nearly always to ask it differently.
    ///
    /// Only from one of your own prompts, and only from one that has a turn
    /// behind it: a prompt whose turn failed never became part of the
    /// conversation, so there is nothing to fork it at — and `/retry` is the
    /// thing that was wanted anyway.
    pub(super) fn fork_conversation(&mut self) {
        let at = self
            .focused
            .filter(|index| matches!(self.entries.get(*index), Some(Entry::User { .. })))
            .or_else(|| {
                self.entries
                    .iter()
                    .rposition(|entry| matches!(entry, Entry::User { .. }))
            });
        let Some(Entry::User {
            text, turn, images, ..
        }) = at.map(|index| &self.entries[index])
        else {
            self.status_card(
                "Nothing to fork",
                "No prompt has been sent in this conversation yet.",
            );
            return;
        };
        let Some(turn) = *turn else {
            self.status_card(
                "That turn never happened",
                "This prompt failed or was cancelled, so the conversation does not \
                 contain it and there is nothing to branch from here.\n\n\
                 /retry sends it again.",
            );
            return;
        };
        let text = text.clone();
        let images = images.clone();

        // The original is already saved and stays in `/resume`; this writes the
        // branch down beside it rather than in place of it.
        self.conversation = self.conversation.fork(turn);
        self.cwd = self.conversation.cwd.clone();
        self.workspace_ready = false;
        self.queued.clear();
        self.files.clear();
        self.pastes.clear();
        self.image_pastes.clear();
        self.checkpoint = None;
        self.changed = None;
        self.prepared_session = None;
        self.detached_session = None;
        self.active_provider = self.conversation.last_provider();
        self.active_model = self
            .active_provider
            .and_then(|provider| self.conversation.native_model(provider))
            .cloned();
        self.reviewer_model = None;
        self.session_input_tokens = 0;
        self.session_output_tokens = 0;
        for run in self.conversation.turns.iter().flat_map(|turn| &turn.runs) {
            let usage = run.usage();
            self.session_input_tokens = self
                .session_input_tokens
                .saturating_add(usage.input_tokens)
                .saturating_add(usage.cache_tokens);
            self.session_output_tokens = self
                .session_output_tokens
                .saturating_add(usage.output_tokens);
        }
        self.session_selection = self
            .provider_sessions()
            .iter()
            .position(|session| Some(session.provider) == self.active_provider)
            .unwrap_or_default();
        self.entries = entries_of(&self.conversation);
        self.save_conversation();
        let text = self.image_chips(text, &images);
        self.set_draft(text);
        self.focused = None;
        self.transcript_selection.borrow_mut().take();
        self.scroll = ScrollState::Follow;
        self.status = format!("forked at turn {}", turn + 1);
        self.status_card(
            "Forked",
            format!(
                "This conversation keeps the {} turn{} before that prompt, and the prompt \
                 is back in the composer to be asked differently.\n\nThe original is \
                 untouched, under /resume.",
                turn,
                if turn == 1 { "" } else { "s" }
            ),
        );
    }

    /// Send the last prompt again, optionally on somebody else.
    ///
    /// This is the one thing on the gap list opencode structurally cannot offer:
    /// Ducky is four subscriptions behind one interface, so "that failed" and
    /// "try someone else" are one command apart rather than a lost afternoon.
    ///
    /// The prompt comes back out of the transcript, which already holds every
    /// one that was sent — including the failed ones, which are exactly the ones
    /// worth retrying. Nothing new is stored to make this work.
    ///
    /// It is *queued* rather than sent from here. `dispatch` is what calls
    /// `command`, so calling `dispatch` back would be a mutual async recursion
    /// the compiler wants boxed — and the queue is already the thing that sends
    /// a message the moment the provider is free.
    pub(super) fn retry(&mut self, target: Option<&str>) {
        let Some(prompt) = self.prompts().last().cloned() else {
            self.status_card(
                "Nothing to retry",
                "No prompt has been sent in this conversation yet.",
            );
            return;
        };
        // A named target moves the conversation, not just this turn: somebody
        // who has just watched one provider fail is unlikely to want the next
        // message going back to it.
        let tier = self.conversation.selection.tier().unwrap_or_default();
        match target {
            None => {}
            Some("auto") => self.conversation.selection = SelectionMode::Auto { tier },
            Some(value) => match value.parse::<ProviderId>() {
                Ok(provider) => {
                    self.conversation.selection = SelectionMode::Provider { provider, tier }
                }
                Err(_) => {
                    self.status_card("Retry", choose_one_of("auto", ProviderId::ALL));
                    return;
                }
            },
        }
        let prompt = self.retry_image_chips(prompt);
        self.queued.push(Pending::queued(prompt));
        self.status = format!("retrying on {}", self.selection_label());
    }

    /// Every command and every key: `/help`, or `F1`.
    ///
    /// Generated from `COMMANDS` and `KEYS`, so neither half can drift from what
    /// the parser accepts or what the handler does.
    ///
    /// This is Ducky's answer to a which-key menu, and it is a different shape on
    /// purpose — see §5.3 in the gap list. A which-key menu discloses what
    /// follows a *leader*; Ducky's keys are flat chords with no leader to press,
    /// so there is no tree to walk down. What is left of the idea is
    /// "discoverability without a manual", and that is one key and one card.
    pub(super) fn help_card(&mut self) {
        self.status_card(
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
        );
    }

    /// Ctrl+P: the conventional way into the command list, for somebody who does
    /// not already know that `/` is the other one.
    ///
    /// It types the `/` rather than opening a dialog. The completion popup over
    /// the composer *is* the command list — searchable, and now fuzzy — so a
    /// second surface listing the same commands would be a second thing to keep
    /// in step with the first, and a worse one: this one you can read while you
    /// finish typing the command it is describing.
    ///
    /// A draft in the box is not touched. Someone mid-sentence is not looking
    /// for the command list, and quietly replacing what they wrote — even
    /// undoably — is not worth the keystroke it saves.
    pub(super) fn open_command_palette(&mut self) {
        self.dismissed_completion = None;
        if self.input.trim_start().starts_with('/') {
            return; // already there
        }
        if !self.input.is_empty() {
            self.status = "clear the composer to browse commands".into();
            self.toast(ToastLevel::Info, "Clear the composer first — Ctrl+C");
            return;
        }
        self.insert_chunk("/");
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
    /// What the popup is offering right now, if anything.
    ///
    /// A mention is looked for first. The two cannot both be true — a draft
    /// starting `/` has no whitespace before a later `@`, so nothing can open a
    /// mention inside a command — but the mention is the cheaper question and it
    /// is the one asked about the caret rather than about the whole draft.
    pub(super) fn completions(&self) -> Completions {
        if self.dismissed_completion.as_deref() == Some(self.input.as_str()) {
            return Completions {
                kind: Completing::Commands,
                span: (0, 0),
                items: Vec::new(),
            };
        }
        if let Some((start, query)) = mention_at(&self.input, self.cursor) {
            return self.mention_suggestions(start, &query);
        }
        Completions {
            kind: Completing::Commands,
            // A command is the whole draft: there is never anything else in the
            // box when one is being typed.
            span: (0, self.input.chars().count()),
            items: self.command_suggestions(),
        }
    }

    fn command_suggestions(&self) -> Vec<Suggestion> {
        let input = self.input.trim_start();
        if !input.starts_with('/') {
            return vec![];
        }
        let mut parts = input.splitn(2, ' ');
        let command = parts.next().unwrap_or("");
        let arg = parts.next();
        if arg.is_none() && !matches!(command, "/model" | "/routing") {
            // Fuzzy rather than by prefix, so `/tsm` finds `/timestamps` and a
            // half-remembered name still lands. The same matcher the `@`-mentions
            // use (see [`mention::score`]).
            //
            // Filtered by it, but *not* reordered by it: this list is curated —
            // the commands are declared roughly in the order people reach for
            // them — and a score would sort by how the query was typed rather
            // than by what is worth showing first. Fuzzy decides what is in the
            // list; the list decides the order.
            return COMMANDS
                .iter()
                .filter(|(name, _)| score(command, name).is_some())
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
            "/retry" => std::iter::once("auto")
                .chain(ProviderId::ALL.into_iter().map(ProviderId::as_str))
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("/retry {v}"),
                    description: "Send the last prompt here instead".into(),
                })
                .collect(),
            "/theme" => Appearance::ALL
                .into_iter()
                .map(Appearance::as_str)
                .filter(|v| v.starts_with(prefix))
                .map(|v| Suggestion {
                    value: format!("/theme {v}"),
                    description: "Appearance, for this session".into(),
                })
                .collect(),
            "/details" => [
                ("thinking", "An agent's reasoning on its way to acting"),
                ("protocol", "What the provider said about the transport"),
                ("code", "A long fenced code block, in full"),
                ("all", "All three"),
                ("off", "None: the conversation only"),
            ]
            .into_iter()
            .filter(|(value, _)| value.starts_with(prefix))
            .map(|(value, description)| Suggestion {
                value: format!("/details {value}"),
                description: description.into(),
            })
            .collect(),
            "/routing" => routing_suggestions(prefix),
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
            // Fuzzy, where the other arguments are matched by prefix. A model is
            // named `provider/model-id`, so a prefix match means "browsing
            // models across providers" is only possible if you start by naming
            // the provider — and `/model opus`, which is how anybody would
            // actually look for it, found nothing at all. The others are single
            // short words where a prefix is the whole name.
            .filter(|s| score(prefix, s.value.strip_prefix("/model ").unwrap_or("")).is_some())
            .collect(),
            _ => vec![],
        }
    }
    /// Take the highlighted suggestion into the draft.
    ///
    /// One undo step: taking a completion is one thing the user did, and Ctrl+Z
    /// has to put back what they had typed rather than half of it.
    pub(super) fn apply_completion(&mut self, completions: &Completions) {
        let index = self.completion.min(completions.len().saturating_sub(1));
        let Some(item) = completions.items.get(index) else {
            return;
        };
        let (from, to) = completions.span;
        // A command that takes an argument, and a mention that is nearly always
        // followed by the rest of the sentence, both want the space typed for
        // them. A command that is complete in itself does not: the space would
        // be an empty argument the parser then has to ignore. And neither wants
        // one where the draft already has it — completing a mention in the
        // middle of a sentence must not push a second space into it.
        let wants = match completions.kind {
            Completing::Files => true,
            Completing::Commands => {
                let value = item.value.as_str();
                matches!(
                    value,
                    "/use"
                        | "/model"
                        | "/tier"
                        | "/agents"
                        | "/review"
                        | "/usage"
                        | "/session"
                        | "/resume"
                        | "/details"
                        | "/theme"
                        | "/retry"
                        | "/routing"
                        | "/routing order"
                        | "/routing prefer"
                        | "/routing avoid"
                        | "/routing limit"
                        | "/routing unknown"
                ) || value.starts_with("/routing order ")
                    || value.starts_with("/routing prefer ")
                    || value.starts_with("/routing avoid ")
            }
        };
        let spaced = self.input.chars().nth(to).is_some_and(char::is_whitespace);
        let value = if wants && !spaced {
            format!("{} ", item.value)
        } else {
            item.value.clone()
        };
        self.snapshot(EditKind::Chunk);
        let (a, b) = (char_byte(&self.input, from), char_byte(&self.input, to));
        self.input.replace_range(a..b, &value);
        self.cursor = from + value.chars().count();
        self.completion = 0;
        self.completion_navigated = None;
        self.anchor = None;
        self.history = None;
    }

    /// Model selection is a setting: accepting a concrete candidate applies it
    /// immediately, while Tab remains an editable completion.
    pub(super) fn accept_model_completion(&mut self, completions: &Completions) -> bool {
        if completions.kind != Completing::Commands
            || !self
                .input
                .split_whitespace()
                .next()
                .is_some_and(|command| command == "/model")
            || completions.is_empty()
        {
            return false;
        }
        // A qualified identifier can be a user-configured alias outside the
        // catalog. Only deliberate navigation may replace it with a suggestion.
        if self.completion_navigated.as_deref() != Some(self.input.as_str())
            && self
                .input
                .split_whitespace()
                .nth(1)
                .and_then(|value| value.split_once('/'))
                .is_some_and(|(provider, id)| {
                    provider.parse::<ProviderId>().is_ok() && !id.is_empty()
                })
        {
            return false;
        }
        // Tab and mouse selection have already filled a concrete value. Keep
        // that exact choice even if fuzzy matching also finds other models.
        if self.completion_navigated.as_deref() != Some(self.input.as_str())
            && let Some(index) = completions
                .items
                .iter()
                .position(|item| item.value == self.input.trim())
        {
            self.completion = index;
        }
        self.apply_completion(completions);
        true
    }

    /// Whether Enter takes the highlighted completion rather than sending the
    /// message.
    pub(super) fn enter_completes(&self, completions: &Completions) -> bool {
        if completions.is_empty() {
            return false;
        }
        match completions.kind {
            // A path is being picked out of a list, and Enter is how you pick —
            // unless it has already been typed in full, in which case Enter
            // sends the message it is part of.
            Completing::Files => !self.mention_completed(),
            // A command typed in full is ready to run, and Enter runs it.
            Completing::Commands => !self.is_complete_command(),
        }
    }
    pub(super) fn is_complete_command(&self) -> bool {
        COMMANDS.iter().any(|(name, _)| *name == self.input.trim()) || self.input.contains(' ')
    }
    pub(super) fn status_card(&mut self, title: impl Into<String>, body: impl Into<String>) {
        let title = title.into();
        let body = body.into();
        self.entries.push(Entry::Status(format!("{title}\n{body}")));
        self.transcript_selection.borrow_mut().take();
        self.scroll = ScrollState::Follow;
    }

    /// Hand the marked message to the clipboard, or the whole conversation when
    /// nothing is marked.
    ///
    /// The message is the obvious thing to want — one answer, one command, one
    /// error — and `/copy` could not offer it until §3.1 gave the transcript an
    /// addressable message to point at.
    pub(super) fn copy_focused_or_transcript(&mut self) {
        if self.copy_selected_text() {
            return;
        }
        let Some(focused) = self.focused else {
            self.copy_transcript();
            return;
        };
        let Some(entry) = self.entries.get(focused) else {
            self.copy_transcript();
            return;
        };
        let mut block = Text::default();
        self.draw_entry(entry, &mut block);
        self.copy_text(&transcript_to_string(&block), "message");
    }

    /// Write the conversation to a file: `/export`, or `/export somewhere.txt`.
    ///
    /// What is written is what is on screen — the same lines `/copy` sends, and
    /// for the same reason. Rebuilding it from Ducky's own record instead would
    /// drop the status cards and the routing notes, which are usually why
    /// somebody is getting a conversation out in the first place.
    ///
    /// Plain text, not markdown. What is on screen *was* markdown and no longer
    /// is: it was consumed to draw the bold and the bullets. Emitting `.md` would
    /// need a second renderer that agrees with the first about everything, and
    /// naming this file `.md` without one would be a lie about its contents.
    pub(super) fn export_transcript(&mut self, path: Option<&str>) {
        let text = transcript_to_string(&self.transcript());
        if text.trim().is_empty() {
            self.status_card("Nothing to export", "The transcript is empty.");
            return;
        }
        let path = match path {
            Some(path) => PathBuf::from(path),
            None => self.cwd.join(export_name(self.conversation.title())),
        };
        match std::fs::write(&path, format!("{text}\n")) {
            Ok(()) => {
                self.status = "exported".into();
                self.status_card(
                    "Exported",
                    format!("{} lines written to\n\n  {}", text.lines().count(), {
                        path.display()
                    }),
                );
            }
            // A card, not a toast: a write that failed is something to act on,
            // and the reason is the whole message.
            Err(error) => {
                self.status = "export failed".into();
                self.status_card(
                    "Could not write it",
                    format!("{}\n\n{error}", path.display()),
                );
            }
        }
    }

    /// Hand the conversation to the terminal's clipboard.
    ///
    /// What is copied is what is on screen — the same lines the transcript
    /// draws, unwrapped. Copying the conversation from Ducky's own record
    /// instead would drop the status cards and the routing notes, which are
    /// usually the reason someone is copying a transcript in the first place.
    ///
    /// The card is worded as a report of what was *sent*, because that is all
    /// Ducky knows: OSC 52 gets no reply. See [`clipboard`].
    pub(super) fn copy_transcript(&mut self) {
        let text = transcript_to_string(&self.transcript());
        self.copy_text(&text, "transcript");
    }

    /// Send `text` to the terminal and report what was sent.
    ///
    /// `what` names it for the toast, so copying one message does not claim the
    /// conversation went with it.
    pub(super) fn copy_text(&mut self, text: &str, what: &str) {
        if text.trim().is_empty() {
            self.status_card("Nothing to copy", format!("The {what} is empty."));
            return;
        }
        // Routine success is a toast; anything the user has to act on stays a
        // card, because a line that vanishes in four seconds is a line they may
        // never have read.
        #[cfg(any(test, feature = "harness"))]
        if !self.clipboard_writes {
            self.clipboard_offers.push(text.to_owned());
            self.toast(ToastLevel::Success, format!("Copied {what}"));
            return;
        }
        match clipboard::copy(text) {
            Ok(clipboard::CopyOutcome::Native) => {
                self.status = "clipboard: copied".into();
                self.toast(ToastLevel::Success, format!("Copied {what}"));
            }
            Ok(clipboard::CopyOutcome::Terminal { sent }) if clipboard::is_oversized(sent) => {
                self.status = "clipboard: sent, may be too large".into();
                self.status_card(
                    "Sent to the clipboard, but it is large",
                    format!(
                        "{} lines ({sent} bytes encoded). Terminals commonly refuse a \
                         paste this big, so check it arrived.",
                        text.lines().count()
                    ),
                );
            }
            Ok(clipboard::CopyOutcome::Terminal { .. }) => {
                self.status = "clipboard: sent".into();
                self.toast(
                    ToastLevel::Success,
                    format!(
                        "Sent the {what} — {} lines — to the clipboard",
                        text.lines().count()
                    ),
                );
            }
            Err(error) => {
                self.status = "clipboard: failed".into();
                self.status_card("Could not reach the terminal", format!("{error:#}"));
            }
        }
    }
}

/// What a rewind moved, and what it deliberately did not.
///
/// The created files are named every time rather than mentioned once, because
/// "rewound" reads as "put back how it was", and a file still sitting there is
/// exactly the part of that sentence which is not true.
fn rewind_report(files: &[String], created: &[String], reinstated: bool) -> String {
    let mut body = match files.len() {
        0 => String::new(),
        1 => format!(
            "1 file {}:\n",
            if reinstated {
                "changed back"
            } else {
                "put back"
            }
        ),
        count => format!(
            "{count} files {}:\n",
            if reinstated {
                "changed back"
            } else {
                "put back"
            }
        ),
    };
    for file in files {
        body.push_str(&format!("  {file}\n"));
    }
    if !created.is_empty() && !reinstated {
        body.push_str(&format!(
            "\n{} left where {} — a file that turn created is not \
             something git can take back, and deleting it is the one part of this \
             that could not be undone again:\n",
            if created.len() == 1 {
                "1 new file".to_owned()
            } else {
                format!("{} new files", created.len())
            },
            if created.len() == 1 {
                "it is"
            } else {
                "they are"
            },
        ));
        for file in created {
            body.push_str(&format!("  {file}\n"));
        }
    }
    body.push_str("\n/rewind again to change your mind.");
    body
}

/// A filename for a conversation: `ducky-fix-the-parser-20260716-2143.txt`.
///
/// Named after the conversation and stamped, because the two things somebody
/// does with an export are find it again and send it to somebody, and both want
/// a name that says what it is. The stamp is what keeps a second export of the
/// same conversation from silently replacing the first.
fn export_name(title: &str) -> String {
    let slug = title
        .chars()
        .map(|character| {
            if character.is_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    // Collapse the runs the mapping above leaves behind, and keep it to a name
    // rather than a sentence: the title can be a whole prompt.
    let slug = slug
        .split('-')
        .filter(|part| !part.is_empty())
        .take(6)
        .collect::<Vec<_>>()
        .join("-");
    let slug = if slug.is_empty() {
        "conversation".to_owned()
    } else {
        slug
    };
    format!(
        "ducky-{slug}-{}.txt",
        chrono::Local::now().format("%Y%m%d-%H%M")
    )
}

/// The transcript as plain text: what is drawn, without the styling.
fn transcript_to_string(text: &Text<'static>) -> String {
    text.lines
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `Choose auto, claude, codex, or mistral.`
///
/// Built from the enum rather than written out, so a new provider or tier cannot
/// leave a stale hint behind in a help message. `extra` is a non-enum choice the
/// command also accepts, such as `auto`; pass `""` for none.
pub(super) fn choose_one_of<T: std::fmt::Display, const N: usize>(
    extra: &str,
    options: [T; N],
) -> String {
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
    use crate::store::Store;

    fn fixture() -> (tempfile::TempDir, Orchestrator) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("test.db")).unwrap();
        let orchestrator = Orchestrator::with_store(crate::Config::default(), true, store)
            .with_usage_database(temp.path().join("usage.db"))
            .without_native_usage();
        (temp, orchestrator)
    }

    /// The draft after completing it, with `|` where the caret ends up.
    fn complete(draft: &str) -> String {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.input = draft.into();
        app.cursor = app.input.chars().count();
        let completions = app.completions();
        app.apply_completion(&completions);
        let mut out = app.input.clone();
        out.insert(char_byte(&out, app.cursor), '|');
        out
    }

    /// A command is the whole draft, and completing one replaces the whole of
    /// it — the behaviour mentions had to be added without disturbing.
    #[test]
    fn completing_a_command_replaces_the_draft() {
        assert_eq!(
            complete("/dif"),
            "/diff|",
            "a command complete in itself gets no space: it would be an empty \
             argument the parser then has to ignore"
        );
        assert_eq!(
            complete("/mod"),
            "/model |",
            "a command taking an argument gets the space typed for it"
        );
        assert_eq!(
            complete("/use cl"),
            "/use claude|",
            "and its argument completes in place"
        );
        assert_eq!(
            complete("/details prot"),
            "/details protocol|",
            "including the halves of /details, which now takes one"
        );
        assert_eq!(complete("/res"), "/resume |");
        assert_eq!(complete("/rev"), "/review |");
    }

    #[tokio::test]
    async fn resume_with_an_unknown_provider_names_every_provider() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let mut screen = super::screen::TestScreen::new(80, 24);

        app.command("/resume invalid", &mut screen).await;

        let Some(Entry::Status(card)) = app.entries.last() else {
            panic!("expected status card");
        };
        for provider in ProviderId::ALL {
            assert!(
                card.contains(&provider.to_string()),
                "missing {provider} in {card:?}"
            );
        }
    }

    #[tokio::test]
    async fn new_keeps_pastes_for_an_active_draft_and_clears_them_when_empty() {
        let (_temp, orchestrator) = fixture();
        let work = tempfile::tempdir().unwrap();
        let mut app = App::new(&orchestrator, work.path().to_path_buf());
        let mut screen = super::screen::TestScreen::new(80, 24);

        let body = (0..20)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.paste(body.clone());
        app.command("/new", &mut screen).await;
        assert_eq!(
            app.expand_pastes(&app.input),
            body,
            "a draft still in the composer keeps its paste chip across a queued /new"
        );

        app.reset_draft();
        app.command("/new", &mut screen).await;
        assert!(app.pastes.is_empty());
        assert!(app.image_pastes.is_empty());
    }

    /// `/copy` with a message marked copies that message. The clipboard itself
    /// is the terminal's, so what is checked is the text that would be sent.
    #[test]
    fn copy_offers_the_marked_message_and_otherwise_the_whole_conversation() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.entries.push(Entry::sent("first question"));
        app.entries.push(Entry::sent("second question"));

        let copied = |app: &App| {
            let Some(focused) = app.focused else {
                return transcript_to_string(&app.transcript());
            };
            let mut block = Text::default();
            app.draw_entry(&app.entries[focused], &mut block);
            transcript_to_string(&block)
        };

        let whole = copied(&app);
        assert!(whole.contains("first question") && whole.contains("second question"));
        assert!(whole.contains("Quack!"), "and Ducky's own cards, as before");

        app.focused = Some(2);
        let one = copied(&app);
        assert!(one.contains("second question"));
        assert!(
            !one.contains("first question") && !one.contains("Quack!"),
            "one message is one message, found {one:?}"
        );
    }

    /// The point of §5.4: a half-remembered name still lands, where prefix
    /// matching needed you to remember the beginning exactly.
    #[test]
    fn a_command_is_found_by_a_fuzzy_name() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let offered = |app: &App| {
            app.completions()
                .items
                .iter()
                .map(|item| item.value.clone())
                .collect::<Vec<_>>()
        };

        app.input = "/tsm".into();
        app.cursor = app.input.chars().count();
        assert_eq!(offered(&app), vec!["/timestamps"]);

        app.input = "/rout".into();
        app.cursor = app.input.chars().count();
        assert_eq!(offered(&app), vec!["/routing"], "a prefix still works");
    }

    /// The list is curated — commands are declared roughly in the order people
    /// reach for them — and fuzzy matching must not resort it.
    #[test]
    fn browsing_every_command_keeps_the_order_they_are_written_in() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.input = "/".into();
        app.cursor = 1;

        let offered = app
            .completions()
            .items
            .iter()
            .map(|item| item.value.clone())
            .collect::<Vec<_>>();
        let declared = COMMANDS.iter().map(|(name, _)| (*name).to_owned());
        assert_eq!(offered, declared.collect::<Vec<_>>());
    }

    /// Ctrl+P is a way in, not a way to lose what you were writing.
    #[test]
    fn the_palette_opens_an_empty_box_and_leaves_a_draft_alone() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        app.open_command_palette();
        assert_eq!(app.input, "/");
        assert_eq!(app.cursor, 1);
        assert!(!app.completions().is_empty(), "and the list is open");

        app.input = "fix the parser".into();
        app.cursor = app.input.chars().count();
        app.open_command_palette();
        assert_eq!(
            app.input, "fix the parser",
            "a draft is somebody mid-thought, not somebody hunting for a command"
        );
    }

    /// §9.1's "browse models across providers". A model is named
    /// `provider/model-id`, so prefix matching meant you could only find one by
    /// naming its provider first — `/model opus`, which is how anybody would
    /// actually look, matched nothing at all.
    #[test]
    fn a_model_is_found_by_its_own_name_not_its_providers() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let offered = |app: &App| {
            app.completions()
                .items
                .iter()
                .map(|item| item.value.clone())
                .collect::<Vec<_>>()
        };

        app.input = "/model opus".into();
        app.cursor = app.input.chars().count();
        let found = offered(&app);
        assert!(
            found.iter().all(|value| value.contains("opus")) && !found.is_empty(),
            "found {found:?}"
        );

        app.input = "/model claude/".into();
        app.cursor = app.input.chars().count();
        assert!(
            offered(&app).iter().all(|value| value.contains("claude/")),
            "naming the provider still narrows to it"
        );
    }

    /// `/theme` completes from the real enum, so the list cannot offer an
    /// appearance the parser would reject.
    #[test]
    fn theme_completes_from_the_appearances_that_exist() {
        assert_eq!(complete("/theme li"), "/theme light|");
        assert_eq!(complete("/them"), "/theme |", "and it takes an argument");
    }

    /// The failed prompt is already in the transcript, so retrying it needs no
    /// new state — and the failed ones are exactly the ones worth retrying.
    #[test]
    fn retry_sends_the_last_prompt_again() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.entries.push(Entry::sent("first"));
        app.entries.push(Entry::sent("the one that failed"));

        app.retry(None);
        assert_eq!(
            app.queued
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>(),
            ["the one that failed"],
            "queued, because the queue is what sends when the provider is free"
        );
        assert!(app.queued[0].send, "and it is on its way, not parked");
    }

    /// The whole point of the entry: move the work to another subscription.
    #[test]
    fn retry_can_send_it_to_somebody_else() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.entries.push(Entry::sent("do the thing"));

        app.retry(Some("codex"));
        assert_eq!(
            app.conversation.selection,
            SelectionMode::Provider {
                provider: ProviderId::Codex,
                tier: ModelTier::default()
            },
            "the conversation moves, not only this turn"
        );
        assert_eq!(app.queued.len(), 1);

        app.retry(Some("auto"));
        assert!(matches!(
            app.conversation.selection,
            SelectionMode::Auto { .. }
        ));
    }

    #[test]
    fn retry_with_nothing_sent_says_so_and_queues_nothing() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.retry(None);
        assert!(app.queued.is_empty());

        app.entries.push(Entry::sent("something"));
        app.retry(Some("nobody"));
        assert!(
            app.queued.is_empty(),
            "and a provider that does not exist sends nothing anywhere"
        );
    }

    /// The hint on the failure card has to name somebody who did not just fail,
    /// or it is advice to do the same thing again.
    #[test]
    fn the_retry_hint_names_a_provider_that_did_not_just_try() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        for provider in ProviderId::ALL {
            app.conversation.selection = SelectionMode::Provider {
                provider,
                tier: ModelTier::default(),
            };
            assert_ne!(app.other_provider(), provider);
        }
    }

    /// The two things anybody does with an export are find it again and send it
    /// to somebody, and both want a name that says what it is.
    #[test]
    fn an_export_is_named_after_the_conversation() {
        let name = export_name("Fix the parser, please!");
        assert!(name.starts_with("ducky-fix-the-parser-please-"), "{name}");
        assert!(name.ends_with(".txt"), "{name}");

        assert!(
            export_name("!!!").starts_with("ducky-conversation-"),
            "a title with no letters in it still names a file"
        );
        let long = export_name("one two three four five six seven eight nine");
        assert!(
            long.starts_with("ducky-one-two-three-four-five-six-"),
            "a whole prompt is a title, and a name is not a sentence: {long}"
        );
    }

    /// The write is the whole feature, so it is the part worth doing for real.
    #[test]
    fn exporting_writes_what_is_on_screen_to_a_file() {
        let (_temp, orchestrator) = fixture();
        let work = tempfile::tempdir().unwrap();
        let mut app = App::new(&orchestrator, work.path().to_path_buf());
        app.entries.push(Entry::sent("fix the parser"));

        app.export_transcript(None);

        let written = std::fs::read_dir(work.path())
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().to_string_lossy().starts_with("ducky-"))
            .expect("an export lands in the working directory");
        let text = std::fs::read_to_string(written.path()).unwrap();
        assert!(text.contains("fix the parser"), "{text}");
        assert!(
            text.contains("Quack!"),
            "and Ducky's own cards, which are usually why you are exporting"
        );
    }

    #[test]
    fn exporting_somewhere_unwritable_says_so_rather_than_claiming_success() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.entries.push(Entry::sent("fix the parser"));

        app.export_transcript(Some("/nowhere/at/all/export.txt"));
        assert_eq!(app.status, "export failed");
    }

    /// A prompt whose turn failed leaves an entry with no turn behind it, so
    /// counting prompts and counting turns give different answers the moment
    /// anything goes wrong. This is why the turn is stamped rather than counted.
    #[test]
    fn a_prompt_knows_which_turn_it_started_and_a_failed_one_knows_it_has_none() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.entries.push(Entry::sent("worked"));
        app.entries
            .push(Entry::sent("failed, so no turn was recorded"));
        app.entries.push(Entry::sent("worked again"));
        // As `record_turn` would leave them: the middle prompt has no turn.
        let stamp = |app: &mut App, entry: usize, turn: Option<usize>| {
            if let Entry::User { turn: slot, .. } = &mut app.entries[entry] {
                *slot = turn;
            }
        };
        stamp(&mut app, 1, Some(0));
        stamp(&mut app, 3, Some(1));

        app.focused = Some(2);
        app.fork_conversation();
        assert_eq!(
            status_card_title(&app).as_deref(),
            Some("That turn never happened"),
            "forking a prompt with no turn behind it says so rather than guessing"
        );
        assert_eq!(app.entries[1..].len(), 4, "and forks nothing");
    }

    /// The reason to rewind to a prompt is nearly always to ask it differently,
    /// so it comes back to the composer rather than being thrown away with the
    /// turns after it.
    #[test]
    fn forking_keeps_what_came_before_and_hands_back_the_prompt() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.conversation
            .record(Turn::sent("first".into(), Vec::new(), None));
        app.conversation.record(Turn::sent(
            "the one that went wrong".into(),
            Vec::new(),
            None,
        ));
        app.entries = entries_of(&app.conversation);
        let original = app.conversation.id.clone();

        // The second prompt: entry 0 is the welcome, 1 is "first", 2 is it.
        app.focused = Some(2);
        app.fork_conversation();

        assert_ne!(app.conversation.id, original, "a branch, not the same one");
        assert_eq!(
            app.conversation
                .turns
                .iter()
                .map(|turn| turn.prompt.as_str())
                .collect::<Vec<_>>(),
            ["first"]
        );
        assert_eq!(app.input, "the one that went wrong", "back in the composer");
    }

    /// A repository with one commit, and a turn recorded against a real patch —
    /// the closest a test gets to a provider having edited something.
    async fn repo_with_a_turn(text_after: &str) -> (tempfile::TempDir, crate::rewind::Changes) {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap();
        };
        run(&["init", "-q", "."]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(dir.path().join("f.txt"), "one\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-qm", "first"]);

        let (from, before) = crate::rewind::checkpoint(dir.path()).await.unwrap();
        std::fs::write(dir.path().join("f.txt"), text_after).unwrap();
        let changes = crate::rewind::changes_since(dir.path(), &from, &before)
            .await
            .unwrap();
        (dir, changes)
    }

    /// End to end: the command finds the turn, moves the file, marks it, and
    /// puts it back on a second call.
    #[tokio::test]
    async fn rewind_takes_a_turn_back_and_the_same_command_reinstates_it() {
        let (_temp, orchestrator) = fixture();
        let (repo, changes) = repo_with_a_turn("one\nthe agent's line\n").await;
        let mut app = App::new(&orchestrator, repo.path().to_path_buf());

        let mut turn = Turn::sent("do the thing".into(), Vec::new(), None);
        turn.changes = Some(changes);
        app.conversation.record(turn);
        app.entries = entries_of(&app.conversation);

        let file = repo.path().join("f.txt");
        app.rewind_turn().await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");
        assert!(app.conversation.turns[0].reverted, "and the turn says so");

        app.rewind_turn().await;
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "one\nthe agent's line\n",
            "the same command puts it back"
        );
        assert!(!app.conversation.turns[0].reverted);
    }

    /// The whole point of the surgical choice: your own later work is not the
    /// turn's to undo. Work you did *elsewhere* is untouched.
    #[tokio::test]
    async fn rewinding_leaves_your_own_later_work_alone() {
        let (_temp, orchestrator) = fixture();
        let (repo, changes) = repo_with_a_turn("one\nthe agent's line\n").await;
        let mut app = App::new(&orchestrator, repo.path().to_path_buf());
        let mut turn = Turn::sent("do the thing".into(), Vec::new(), None);
        turn.changes = Some(changes);
        app.conversation.record(turn);
        app.entries = entries_of(&app.conversation);

        // You get on with something of your own, in another file.
        let mine = repo.path().join("mine.txt");
        std::fs::write(&mine, "my own work\n").unwrap();

        app.rewind_turn().await;
        assert_eq!(
            std::fs::read_to_string(repo.path().join("f.txt")).unwrap(),
            "one\n",
            "the turn's line went"
        );
        assert_eq!(
            std::fs::read_to_string(&mine).unwrap(),
            "my own work\n",
            "and yours is none of its business"
        );
    }

    /// **How close is too close.** `git apply` matches three lines of context, so
    /// an edit of your own *next to* the turn's is close enough to be ambiguous —
    /// and rewind refuses rather than deciding which of you meant it. Nothing
    /// moves. This is the boundary of what "leaves your work alone" promises, and
    /// it is worth a test rather than a footnote.
    #[tokio::test]
    async fn an_edit_beside_the_turns_own_is_a_refusal_not_a_guess() {
        let (_temp, orchestrator) = fixture();
        let (repo, changes) = repo_with_a_turn("one\nthe agent's line\n").await;
        let mut app = App::new(&orchestrator, repo.path().to_path_buf());
        let mut turn = Turn::sent("do the thing".into(), Vec::new(), None);
        turn.changes = Some(changes);
        app.conversation.record(turn);
        app.entries = entries_of(&app.conversation);

        let file = repo.path().join("f.txt");
        std::fs::write(&file, "one\nthe agent's line\nmine, right beside it\n").unwrap();

        app.rewind_turn().await;
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "one\nthe agent's line\nmine, right beside it\n",
            "nothing moved"
        );
        assert_eq!(status_card_title(&app).as_deref(), Some("Nothing moved"));
        assert!(
            !app.conversation.turns[0].reverted,
            "and the turn still stands"
        );
    }

    /// A directory git does not track is the one the trust dialog warns about,
    /// and rewind is what that warning was about.
    #[tokio::test]
    async fn rewind_without_git_says_what_trust_already_said() {
        let (_temp, orchestrator) = fixture();
        let work = tempfile::tempdir().unwrap();
        let mut app = App::new(&orchestrator, work.path().to_path_buf());
        app.conversation
            .record(Turn::sent("do the thing".into(), Vec::new(), None));
        app.entries = entries_of(&app.conversation);

        app.rewind_turn().await;
        let card = status_card_title(&app);
        assert_eq!(card.as_deref(), Some("Nothing here can be rewound"));
        assert!(
            app.entries
                .iter()
                .any(|entry| matches!(entry, Entry::Status(text) if text.contains("git init"))),
            "and names the way to get the safety net back"
        );
    }

    /// The last card pushed into the transcript, by title.
    fn status_card_title(app: &App) -> Option<String> {
        app.entries.iter().rev().find_map(|entry| match entry {
            Entry::Status(text) => text.lines().next().map(str::to_owned),
            _ => None,
        })
    }

    #[test]
    fn command_registry_contains_required_pages() {
        for name in [
            "/status", "/stats", "/usage", "/config", "/use", "/model", "/tier", "/agents",
            "/session",
        ] {
            assert!(COMMANDS.iter().any(|(value, _)| *value == name));
        }
    }

    /// The inventory, which is only worth having if it cannot go quietly stale.
    const FEATURES: &str = include_str!("../../docs/features.md");

    /// The first column of every table row in `docs/features.md`, for rows whose
    /// first cell is a single backticked token.
    ///
    /// Deliberately over the whole document rather than one section: a command
    /// moved between the tables there is still documented, and this check is
    /// about whether it is written down, not where.
    fn documented(prefix: &str) -> Vec<String> {
        FEATURES
            .lines()
            .filter_map(|line| line.trim().strip_prefix("| `"))
            .filter_map(|rest| rest.split('`').next())
            .filter(|token| token.starts_with(prefix))
            .map(str::to_owned)
            .collect()
    }

    /// Every command is in the inventory, and every command in the inventory is
    /// real.
    ///
    /// Both directions on purpose. Forward catches a command shipped without a
    /// line in the document; backward catches a line left behind by one that was
    /// renamed or removed — which is the failure that made the *planning*
    /// document wrong about Ducky six times.
    ///
    /// Aliases (`/exit`, `/clear`, `/keys`, …) are named in prose there rather
    /// than tabled, because they are spellings of a feature rather than features.
    #[test]
    fn the_features_doc_lists_every_command() {
        let listed = documented("/");
        for (name, _) in COMMANDS {
            assert!(
                listed.iter().any(|row| row == name),
                "docs/features.md has no row for {name}"
            );
        }
        for row in &listed {
            assert!(
                COMMANDS.iter().any(|(name, _)| name == row),
                "docs/features.md lists {row}, which is not a command"
            );
        }
        assert_eq!(listed.len(), COMMANDS.len(), "and each of them once");
    }

    /// Every key is in the inventory, and every key in it is real.
    ///
    /// Only the keys that are Ducky's own, which is what `KEYS` is: `Enter`, the
    /// five meanings of `Up`/`Down`, and the keys a dialog owns while it is open
    /// belong to one surface each and say so on screen. The document names them
    /// in prose beneath the table, for the same reason `/help` does not list them.
    #[test]
    fn the_features_doc_lists_every_key() {
        // Keys are the rows that are not commands, not `ducky …`, and not a
        // dotted config path.
        let listed = FEATURES
            .lines()
            .filter_map(|line| line.trim().strip_prefix("| `"))
            .filter_map(|rest| rest.split('`').next())
            .filter(|token| {
                !token.starts_with('/')
                    && !token.starts_with("ducky")
                    && !token.starts_with("--")
                    && !token.contains('.')
            })
            .collect::<Vec<_>>();
        for (key, _) in KEYS {
            assert!(
                listed.contains(key),
                "docs/features.md has no row for the {key} key"
            );
        }
        for row in &listed {
            assert!(
                KEYS.iter().any(|(key, _)| key == row),
                "docs/features.md lists a {row} key, which is not bound"
            );
        }
    }

    /// A row that says something different from what `/help` says is a row that
    /// will be believed and be wrong.
    #[test]
    fn the_features_doc_describes_each_command_the_way_help_does() {
        for (name, description) in COMMANDS {
            assert!(
                FEATURES.contains(&format!("| `{name}` | {description} |")),
                "docs/features.md describes {name} differently from /help — expected: {description}"
            );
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
