//! The five pages the panel draws.
//!
//! Each is a pure function from Ducky's current state to the text of one tab.
//! None of them fetches anything: the panel refreshes provider status, and these
//! only report what it found.

use super::*;

impl<'a> App<'a> {
    pub(super) fn freshness(&self) -> String {
        if self.status_refresh.is_some() {
            return "refreshing…".into();
        }
        self.status_refreshed_at
            .map(|at| format!("updated {} ago", format_elapsed(at.elapsed())))
            .unwrap_or_else(|| "not refreshed yet".into())
    }
    pub(super) fn status_text(&self) -> Text<'static> {
        let sessions = self.provider_sessions();
        let session = sessions.get(self.session_selection);
        let mut text = Text::from(vec![
            row(
                "Version",
                env!("CARGO_PKG_VERSION").to_owned(),
                theme().text_muted,
            ),
            row(
                "Working dir",
                self.cwd.display().to_string(),
                theme().text_muted,
            ),
            row(
                "Config",
                crate::Config::path()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|_| "unavailable".into()),
                theme().text_muted,
            ),
            // Codex declines an untracked directory and Vibe drops AGENTS.md in
            // one it does not trust, so say so here rather than letting the user
            // meet it as a failed request.
            match (
                is_version_controlled(&self.cwd),
                self.orchestrator.directory_trust(&self.cwd),
            ) {
                (true, _) => row("Version control", "git".to_owned(), theme().text_muted),
                (false, Some(Trust::Trusted)) => row(
                    "Version control",
                    "none · you trust this directory · agent edits cannot be undone".to_owned(),
                    theme().warning,
                ),
                (false, Some(Trust::Untrusted)) => row(
                    "Version control",
                    "none · not trusted · Codex will not run here · /trust".to_owned(),
                    theme().warning,
                ),
                (false, None) => row(
                    "Version control",
                    "none · Ducky will ask before Codex or Vibe runs · /trust".to_owned(),
                    theme().warning,
                ),
            },
            Line::raw(""),
            row("Selection", self.selection_label(), theme().primary),
            row(
                "Provider",
                self.footer_provider()
                    .map(|provider| provider_title(provider).to_owned())
                    .unwrap_or_else(|| "auto".into()),
                theme().primary,
            ),
            row("Model", self.footer_model(), theme().primary),
            row("Effort", self.effort_label(), theme().text_muted),
            row(
                "Approval",
                self.conversation.approval.label().to_owned(),
                theme().text_muted,
            ),
            row(
                "Sub-agents",
                if self.conversation.subagents {
                    "adaptive"
                } else {
                    "off"
                }
                .to_owned(),
                theme().text_muted,
            ),
            Line::raw(""),
            row(
                "Session tokens",
                self.session_token_label(),
                theme().text_muted,
            ),
            row(
                "Provider chat",
                session
                    .map(|session| {
                        format!(
                            "{} · {} · {}",
                            session.title,
                            session.status,
                            provider_title(session.provider)
                        )
                    })
                    .unwrap_or_else(|| "none captured yet".into()),
                theme().text_muted,
            ),
            row(
                "Session ID",
                session
                    .and_then(|session| session.native_id.clone())
                    .unwrap_or_else(|| "not exposed by the provider".into()),
                theme().text_subtle,
            ),
        ]);
        text.push_line("");
        text.push_line(row(
            "Live quota",
            format!(
                "{}/{} providers reporting · {}",
                self.providers_reporting_quota(),
                ProviderId::ALL.len(),
                self.freshness()
            ),
            theme().text_muted,
        ));
        text
    }
    pub(super) fn providers_reporting_quota(&self) -> usize {
        self.quota
            .values()
            .filter(|metadata| {
                metadata
                    .quota_windows
                    .iter()
                    .any(|window| window.used_percent.is_some())
            })
            .count()
    }
    pub(super) fn providers_text(&self, width: u16) -> Text<'static> {
        let mut text = Text::default();
        for provider in ProviderId::ALL {
            for line in self.status_block(provider, width) {
                text.push_line(line);
            }
        }
        text.push_line(Line::styled(
            format!(
                "{}/{} providers report live quota · {} · r to refresh",
                self.providers_reporting_quota(),
                ProviderId::ALL.len(),
                self.freshness()
            ),
            Style::default().fg(theme().text_subtle),
        ));
        text
    }
    pub(super) fn usage_text(&self, width: u16) -> Text<'static> {
        let mut text = Text::default();
        text.push_line(heading("This Ducky session"));
        text.push_line(row(
            "Tokens",
            self.session_token_label(),
            theme().text_muted,
        ));
        text.push_line(row(
            "Provider chats",
            self.provider_sessions().len().to_string(),
            theme().text_muted,
        ));
        text.push_line("");

        text.push_line(heading("Observed locally"));
        text.push_line(Line::styled(
            "Requests Ducky itself made from this machine. This is not subscription quota.",
            Style::default().fg(theme().text_subtle),
        ));
        for provider in ProviderId::ALL {
            let value = self
                .observed_usage
                .get(&provider)
                .map(|summary| {
                    format!(
                        "{} req · {} tokens · ${:.4}",
                        summary.requests,
                        compact_number(
                            summary
                                .input_tokens
                                .saturating_add(summary.output_tokens)
                                .saturating_add(summary.cache_tokens)
                        ),
                        summary.cost_usd
                    )
                })
                .unwrap_or_else(|| "no local requests".into());
            text.push_line(row(provider_title(provider), value, theme().text_muted));
        }
        text.push_line("");

        text.push_line(heading("Provider-reported limits"));
        for provider in ProviderId::ALL {
            let windows = self
                .quota
                .get(&provider)
                .map(|metadata| visible_windows(&metadata.quota_windows))
                .unwrap_or_default();
            if windows.is_empty() {
                continue;
            }
            text.push_line(Line::styled(
                provider_title(provider),
                Style::default()
                    .fg(theme().primary)
                    .add_modifier(Modifier::BOLD),
            ));
            for window in windows {
                text.push_line(quota_line(window, width));
            }
            text.push_line("");
        }
        if self.providers_reporting_quota() == 0 {
            text.push_line(Line::styled(
                "No provider CLI reported a usable percentage. Press r to refresh.",
                Style::default().fg(theme().text_subtle),
            ));
        }
        text
    }
    pub(super) fn config_text(&self, section: usize) -> Text<'static> {
        let config = self.orchestrator.config();
        let mut text = Text::default();
        match section {
            0 => {
                let routing = &config.routing;
                text.push_line(row(
                    "Adaptive team",
                    routing.adaptive_team.to_string(),
                    theme().text_muted,
                ));
                text.push_line(row(
                    "Review risky tasks",
                    routing.review_risky_tasks.to_string(),
                    theme().text_muted,
                ));
                text.push_line(row(
                    "Cooldown",
                    format!("{}s", routing.cooldown_seconds),
                    theme().text_muted,
                ));
                // The session may have overridden the configured policy.
                let policy = self.orchestrator.provider_policy();
                text.push_line(row(
                    "Strategy",
                    policy.strategy.to_string(),
                    theme().text_muted,
                ));
                text.push_line(row(
                    "Quota limit",
                    policy
                        .max_quota_used_percent
                        .map_or_else(|| "none".into(), |limit| format!("{limit:.0}% used")),
                    theme().text_muted,
                ));
                text.push_line(row(
                    "Unknown quota",
                    policy.unknown_quota.to_string(),
                    theme().text_muted,
                ));
                text.push_line(row(
                    "Prefer",
                    provider_list(&policy.prefer, "no preference"),
                    theme().text_muted,
                ));
                text.push_line(row(
                    "Order",
                    provider_list(&policy.order, "unset"),
                    theme().text_muted,
                ));
                text.push_line(row(
                    "Avoid",
                    provider_list(&policy.avoid, "none"),
                    theme().text_muted,
                ));
            }
            1 => {
                let policy = &config.policy;
                text.push_line(row(
                    "Launch approval",
                    policy.require_launch_approval.to_string(),
                    theme().text_muted,
                ));
                text.push_line(row(
                    "Integration approval",
                    policy.require_integration_approval.to_string(),
                    theme().text_muted,
                ));
                text.push_line(row(
                    "Network tools",
                    policy.allow_network_tools.to_string(),
                    theme().text_muted,
                ));
                text.push_line(row(
                    "Worktree base",
                    config.interface.worktree_base.label().to_owned(),
                    theme().text_muted,
                ));
            }
            _ => {
                for (provider, settings) in &config.providers {
                    text.push_line(Line::from(vec![
                        Span::styled(
                            format!("{:<12}", provider_title(*provider)),
                            Style::default()
                                .fg(theme().primary)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            if settings.enabled {
                                "enabled"
                            } else {
                                "disabled"
                            },
                            Style::default().fg(if settings.enabled {
                                theme().success
                            } else {
                                theme().text_subtle
                            }),
                        ),
                    ]));
                    text.push_line(row(
                        "  command",
                        settings.command.clone(),
                        theme().text_muted,
                    ));
                    if !settings.strengths.is_empty() {
                        text.push_line(row(
                            "  strengths",
                            settings.strengths.join(", "),
                            theme().text_subtle,
                        ));
                    }
                    if let Some(limit) = settings.daily_request_limit {
                        text.push_line(row(
                            "  daily limit",
                            format!("{limit} requests"),
                            theme().text_subtle,
                        ));
                    }
                    text.push_line("");
                }
            }
        }
        text.push_line("");
        text.push_line(Line::styled(
            "Read-only. Edit the config file to change these values.",
            Style::default().fg(theme().text_subtle),
        ));
        text
    }
    /// One compact provider block: a health line, one small bar per quota
    /// window, and locally observed usage.
    pub(super) fn status_block(&self, provider: ProviderId, width: u16) -> Vec<Line<'static>> {
        let status = self.provider_statuses.get(&provider);
        let (dot, health) = match status {
            None => (theme().text_subtle, "not checked"),
            Some(status) if status.available() => (theme().success, "available"),
            Some(status) if !status.installed => (theme().error, "not installed"),
            Some(status) if !status.enabled => (theme().text_subtle, "disabled"),
            Some(status) if !status.supported() => (theme().error, "unsupported"),
            Some(_) => (theme().warning, "cooling down"),
        };
        let observed = self
            .observed_usage
            .get(&provider)
            .map(observed_usage_label)
            .unwrap_or_else(|| "no local requests".into());
        let mut lines = vec![Line::from(vec![
            Span::styled("● ", Style::default().fg(dot)),
            Span::styled(
                format!("{:<9}", provider_title(provider)),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{health:<14}"), Style::default().fg(dot)),
            Span::styled(observed, Style::default().fg(theme().text_subtle)),
        ])];
        let windows = self
            .quota
            .get(&provider)
            .map(|metadata| visible_windows(&metadata.quota_windows))
            .unwrap_or_default();
        if windows.is_empty() {
            lines.push(Line::styled(
                "  no live quota reported by this CLI",
                Style::default().fg(theme().text_subtle),
            ));
        }
        for window in windows {
            lines.push(quota_line(window, width));
        }
        lines.push(Line::raw(""));
        lines
    }
    pub(super) fn agents_text(&self) -> Text<'static> {
        let mut text = Text::from(vec![
            heading("Primary"),
            row(
                "Provider",
                self.active_provider
                    .map(|provider| provider_title(provider).to_owned())
                    .unwrap_or_else(|| "not selected".into()),
                theme().primary,
            ),
            row(
                "Model",
                self.active_model
                    .as_ref()
                    .map(|model| model.display_name.clone())
                    .unwrap_or_else(|| "not resolved".into()),
                theme().text_muted,
            ),
            row("State", self.activity.clone(), theme().text_muted),
            Line::raw(""),
            heading("Reviewer"),
            row(
                "Policy",
                match self.conversation.review_mode() {
                    ReviewMode::Always => "every turn · /review",
                    ReviewMode::Never => "off",
                    ReviewMode::Auto => "adaptive · risky tasks only",
                }
                .to_owned(),
                theme().accent,
            ),
            row(
                "Model",
                self.reviewer_model
                    .as_ref()
                    .map(|model| model.display_name.clone())
                    .unwrap_or_else(|| "none used".into()),
                theme().accent,
            ),
        ]);
        let runs = self.latest_runs();
        if !runs.is_empty() {
            text.push_line("");
            text.push_line(heading("This turn"));
            for run in runs {
                for agent in run.agents() {
                    // The root of a run is the agent Ducky started; everything
                    // deeper is one the provider spawned for itself.
                    let name = if agent.path.is_root() {
                        match run.role {
                            RunRole::Primary => provider_title(run.provider).to_owned(),
                            RunRole::Reviewer => {
                                format!("reviewer · {}", provider_title(run.provider))
                            }
                        }
                    } else {
                        [agent.kind.clone(), Some(agent.label.clone())]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" · ")
                    };
                    let state = match agent.state {
                        State::Running => "running",
                        State::Done => "done",
                        State::Failed => "stopped",
                    };
                    let detail = [
                        agent
                            .model
                            .as_ref()
                            .map(|model| model.display_name.clone())
                            .unwrap_or_else(|| "model unreported".into()),
                        state.to_owned(),
                        format!("{} out", compact_number(agent.usage.output_tokens)),
                        format_elapsed(agent.elapsed()),
                    ]
                    .join(" · ");
                    text.push_line(Line::from(vec![
                        Span::styled(
                            format!("  {}{name}  ", "  ".repeat(agent.path.depth())),
                            Style::default().fg(if agent.path.is_root() {
                                match run.role {
                                    RunRole::Primary => theme().primary,
                                    RunRole::Reviewer => theme().accent,
                                }
                            } else {
                                theme().info
                            }),
                        ),
                        Span::styled(detail, Style::default().fg(theme().text_subtle)),
                    ]));
                }
            }
        }

        text.push_line("");
        text.push_line(Line::styled(
            "Ducky adds an independent Fast-tier reviewer only for risky tasks. Reviewer output is labeled separately and stays out of the conversation context. Agents nested below a run are ones the provider spawned for itself.",
            Style::default().fg(theme().text_subtle),
        ));
        text.push_line("");
        text.push_line(Line::styled(
            "/agents auto enables adaptive review · /agents off disables it",
            Style::default().fg(theme().text_subtle),
        ));
        text
    }
    /// The runs belonging to the most recent turn: the primary, the reviewer if
    /// one was used, and any agents they spawned.
    pub(super) fn latest_runs(&self) -> Vec<&AgentRun> {
        let turn = self
            .entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::User { .. }))
            .map(|start| start + 1)
            .unwrap_or_default();
        self.entries[turn..]
            .iter()
            .filter_map(|entry| match entry {
                Entry::Run(run) => Some(run.as_ref()),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{store::Store, usage::quota::QuotaSource};

    /// A temporary store: a test must neither read nor write the user's own
    /// history. Mirrors `stats.rs`'s `render`.
    fn fixture() -> (tempfile::TempDir, Orchestrator) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("test.db")).unwrap();
        let orchestrator = Orchestrator::with_store(crate::Config::default(), true, store)
            .with_usage_database(temp.path().join("usage.db"))
            .without_native_usage();
        (temp, orchestrator)
    }

    fn window(used_percent: Option<f64>) -> QuotaWindow {
        QuotaWindow {
            label: "current week".into(),
            used_percent,
            window_minutes: None,
            resets_at: None,
            source: QuotaSource::ProviderReported,
        }
    }

    fn reporting(windows: Vec<QuotaWindow>) -> ProviderMetadata {
        ProviderMetadata {
            model: None,
            quota_windows: windows,
        }
    }

    /// A page's text as the plain lines it would put on screen.
    fn plain(text: &Text<'static>) -> String {
        text.lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The count behind "n/3 providers reporting". `AGENTS.md` allows a global
    /// summary to say *how many* providers have known data, precisely because it
    /// forbids averaging their incompatible windows into one percentage — so
    /// this number is the only honest global figure on the panel, and it means
    /// nothing if a provider that declined to answer is counted as having.
    #[test]
    fn a_provider_that_will_not_say_is_not_counted_as_reporting() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.quota = [
            (ProviderId::Claude, reporting(vec![window(Some(40.0))])),
            // Refreshed, present, and saying nothing about how much is left.
            (ProviderId::Codex, reporting(vec![window(None)])),
            // Answered, with no windows at all.
            (ProviderId::Mistral, ProviderMetadata::default()),
        ]
        .into_iter()
        .collect();

        assert_eq!(
            app.providers_reporting_quota(),
            1,
            "a window with no percentage was counted as a provider reporting quota"
        );
    }

    /// One window with a number is enough — a provider that reports its weekly
    /// limit but not its five-hour one is still reporting.
    #[test]
    fn a_provider_reporting_any_window_is_counted_once() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.quota = [(
            ProviderId::Claude,
            reporting(vec![window(None), window(Some(12.0)), window(None)]),
        )]
        .into_iter()
        .collect();

        assert_eq!(app.providers_reporting_quota(), 1);
    }

    /// `/usage` is what Ducky watched itself do from this machine. It is not
    /// subscription quota and `AGENTS.md` forbids labelling it as such — the two
    /// are a tab apart in the same panel, which is exactly why the page has to
    /// say which one it is.
    #[test]
    fn the_usage_page_says_it_is_not_subscription_quota() {
        let (_temp, orchestrator) = fixture();
        let app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let text = plain(&app.usage_text(80));

        assert!(
            text.contains("This is not subscription quota."),
            "the observed-usage page did not disclaim subscription quota:\n{text}"
        );
        assert!(
            text.contains("Observed locally"),
            "the observed-usage page did not say what it is:\n{text}"
        );
    }

    /// Ducky has not asked anyone anything yet, and must not imply it has. "not
    /// refreshed yet" and "0% used" are different claims.
    #[test]
    fn a_panel_that_has_not_refreshed_says_so_rather_than_reporting_zero() {
        let (_temp, orchestrator) = fixture();
        let app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        assert_eq!(app.freshness(), "not refreshed yet");
        let text = plain(&app.providers_text(80));
        assert!(
            text.contains("0/5 providers report live quota"),
            "an unrefreshed panel did not say nobody had reported:\n{text}"
        );
    }

    /// A directory git does not track is the question `/trust` exists to ask.
    /// The page states the consequence each provider actually has rather than
    /// flattening them into one warning, and every unanswered case names the
    /// command that answers it.
    #[test]
    fn an_untracked_directory_is_reported_with_the_command_that_answers_it() {
        let (_temp, orchestrator) = fixture();
        let temp = tempfile::tempdir().unwrap();
        let app = App::new(&orchestrator, temp.path().to_path_buf());
        let text = plain(&app.status_text());

        assert!(
            text.contains("Version control") && text.contains("none"),
            "an untracked directory was not reported:\n{text}"
        );
        assert!(
            text.contains("/trust"),
            "the user was told there is no git, but not what to do about it:\n{text}"
        );
    }

    /// Every page lines a label up against its value. A label that runs into its
    /// value makes the column unreadable, and the longest one is the test.
    #[test]
    fn a_long_label_never_runs_into_its_value() {
        let line = row("Integration approval", "true".into(), theme().text_muted).to_string();
        assert!(line.starts_with("Integration approval "));
        assert!(line.ends_with(" true"));
        assert!(
            row("Cooldown", "300s".into(), theme().text_muted)
                .to_string()
                .starts_with("Cooldown  ")
        );
    }
}
