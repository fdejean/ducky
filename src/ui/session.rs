//! The provider-native session strip, and handing the terminal to a provider CLI.

use super::screen::Screen;
use super::*;

#[derive(Clone)]
pub(super) struct ProviderSessionEntry {
    pub(super) provider: ProviderId,
    pub(super) native_id: Option<String>,
    pub(super) title: String,
    pub(super) status: String,
    pub(super) effort: String,
    pub(super) model: ModelIdentity,
}

impl<'a> App<'a> {
    pub(super) fn focus_sessions(&mut self) {
        self.transcript_selection.borrow_mut().take();
        let sessions = self.provider_sessions();
        if !sessions.is_empty() {
            self.session_selection = sessions.len() - 1;
            self.composer_focus = ComposerFocus::Sessions;
        }
    }

    pub(super) async fn open_latest_session(
        &mut self,
        requested: Option<ProviderId>,
        screen: &mut dyn Screen,
    ) {
        let index = self
            .provider_sessions()
            .iter()
            .rposition(|session| requested.is_none_or(|provider| session.provider == provider));
        let Some(index) = index else {
            self.status_card(
                "Provider session",
                requested.map_or_else(
                    || "No provider session is available yet.".into(),
                    |provider| format!("No {provider} session is available yet."),
                ),
            );
            return;
        };
        self.session_selection = index;
        self.open_session_at(index, screen).await;
    }

    pub(super) fn native_session_error(&self, session: &ProviderSessionEntry) -> Option<String> {
        let native_id = session.native_id.as_deref()?;
        self.orchestrator
            .resume_session(
                session.provider,
                native_id,
                &session.model.id,
                &session.model.display_name,
                self.provider_statuses
                    .get(&session.provider)
                    .and_then(|status| status.version.as_deref()),
            )
            .err()
            .map(|error| format!("{error:#}"))
    }

    pub(super) async fn open_session_at(&mut self, index: usize, screen: &mut dyn Screen) {
        if !self.native_workspace_allowed(index) {
            return;
        }
        let Some(session) = self.provider_sessions().get(index).cloned() else {
            return;
        };
        let Some(native_id) = session.native_id.as_deref() else {
            self.status_card(
                "Provider session unavailable",
                format!(
                    "{} did not expose a resumable ID for “{}”.",
                    session.provider, session.title
                ),
            );
            return;
        };
        let mut spec = match self.orchestrator.resume_session(
            session.provider,
            native_id,
            &session.model.id,
            &session.model.display_name,
            self.provider_statuses
                .get(&session.provider)
                .and_then(|status| status.version.as_deref()),
        ) {
            Ok(spec) => spec,
            Err(error) => {
                self.status_card("Provider session unavailable", format!("{error:#}"));
                return;
            }
        };
        spec = spec.with_workspace_consent(self.orchestrator.workspace_consent(&self.cwd));
        let captured = screen.capture_native_handoff(session.provider, native_id);
        let simulated = if captured {
            let outcome = screen.native_handoff_outcome();
            if outcome.is_none() {
                self.status = format!("resuming {} session", session.provider);
                let _ = screen.render(&mut |frame| self.draw(frame));
                return;
            }
            outcome
        } else {
            None
        };
        if !captured && !self.native_cli_enabled {
            self.status_card(
                "Provider session unavailable",
                "Native CLI launch is disabled in this interface fixture.",
            );
            return;
        }
        let detached_matches = self
            .detached_session
            .as_ref()
            .is_some_and(|detached| detached.matches(spec.provider, native_id));
        let prepared_matches = self
            .prepared_session
            .as_ref()
            .is_some_and(|prepared| prepared.matches(spec.provider, native_id));
        // Only warm a fresh process when there is neither a live session to return
        // to nor a prewarm already waiting for this exact session.
        if !captured
            && spec.provider == ProviderId::Claude
            && !detached_matches
            && !prepared_matches
        {
            self.prewarm_session(index);
        }
        self.status = if detached_matches {
            format!("returning to {} session", spec.provider)
        } else {
            format!("resuming {} session", spec.provider)
        };
        // Keep Ducky's alternate screen visible during the provider's cold start.
        // The native CLI inherits the same TTY and replaces this screen with its
        // first render, avoiding a flash of the underlying shell in between.
        let _ = screen.render(&mut |frame| self.draw(frame));

        // Prefer a live session the user detached from, then a prewarm, then a
        // cold launch. A detach outcome always parks the session in the dedicated
        // slot so it survives the Ducky work the user came back to do.
        let result = if let Some(outcome) = simulated {
            outcome
        } else if detached_matches {
            let mut live = self
                .detached_session
                .take()
                .expect("detached session exists");
            let outcome = live.interact();
            if matches!(outcome, Ok(SessionOutcome::Detached)) {
                self.detached_session = Some(live);
            }
            outcome
        } else if prepared_matches {
            let mut prepared = self
                .prepared_session
                .take()
                .expect("prepared session exists");
            let outcome = prepared.interact();
            if matches!(outcome, Ok(SessionOutcome::Detached)) {
                self.detached_session = Some(prepared);
            }
            outcome
        } else {
            // No warm or detached session to attach to: launch a cold one in its
            // own pseudo-terminal. Going through a PTY rather than inheriting the
            // TTY is what lets Ducky sit in the I/O path and honour the detach key
            // for every provider, not just the prewarmed one.
            let size = crossterm::terminal::size().unwrap_or((80, 24));
            match PreparedNativeSession::spawn(&spec, native_id, &self.cwd, size) {
                Ok(mut live) => {
                    let outcome = live.interact();
                    if matches!(outcome, Ok(SessionOutcome::Detached)) {
                        self.detached_session = Some(live);
                    }
                    outcome
                }
                Err(error) => Err(error),
            }
        };

        match &result {
            Ok(outcome)
                if matches!(outcome, SessionOutcome::Detached)
                    || matches!(outcome, SessionOutcome::Exited(status) if status.success()) =>
            {
                if let Err(error) = self
                    .sync_native_session(session.provider, native_id.to_owned())
                    .await
                {
                    self.status_card(
                        "Provider conversation not refreshed",
                        format!(
                            "Returned from {} but could not read its updated chat: {error:#}",
                            session.provider
                        ),
                    );
                }
            }
            _ => {}
        }

        match result {
            Ok(SessionOutcome::Detached) => {
                self.status = format!("detached from {} session", spec.provider);
                // The live session is parked in its own slot; the prewarm slot is
                // untouched, so there is nothing to re-warm here.
                self.resume_ducky_screen(screen);
                return;
            }
            Ok(SessionOutcome::Exited(status)) if status.success() => {
                self.status = format!("returned from {} session", spec.provider);
            }
            Ok(SessionOutcome::Exited(status)) => {
                self.status = "provider session failed".into();
                self.status_card(
                    "Provider session failed",
                    format!("{} exited with {:?}.", spec.provider, status.code()),
                );
            }
            Err(error) => {
                self.status = "provider session failed".into();
                self.status_card(
                    "Provider session failed",
                    format!("Could not launch {}: {error:#}", spec.provider),
                );
            }
        }
        if !captured && session.provider == ProviderId::Claude {
            self.prewarm_session(index);
        }
        self.resume_ducky_screen(screen);
    }

    pub(super) fn resume_ducky_screen(&mut self, screen: &mut dyn Screen) {
        // The program that had the screen will have named the window after
        // itself. Forget what Ducky last set so the next frame says it again
        // rather than deciding the title is already right.
        self.title.clear();
        screen.discard_native_events();
        // Reasserting raw mode and painting the replacement frame is one atomic
        // step, and it belongs to the screen: see `Screen::resume`.
        screen.resume(&mut |frame| self.draw(frame));
    }

    pub(super) fn prewarm_session(&mut self, index: usize) {
        if !self.native_cli_enabled
            || self.active_run.is_some()
            || (self.workspace_trust_required
                && self.orchestrator.workspace_consent(&self.cwd).is_none())
        {
            return;
        }
        let Some(session) = self.provider_sessions().get(index).cloned() else {
            return;
        };
        let Some(native_id) = session.native_id.as_deref() else {
            return;
        };
        if session.provider != ProviderId::Claude {
            self.prepared_session = None;
            return;
        }
        if self
            .prepared_session
            .as_ref()
            .is_some_and(|prepared| prepared.matches(session.provider, native_id))
        {
            return;
        }
        let Ok(mut spec) = self.orchestrator.resume_session(
            session.provider,
            native_id,
            &session.model.id,
            &session.model.display_name,
            self.provider_statuses
                .get(&session.provider)
                .and_then(|status| status.version.as_deref()),
        ) else {
            return;
        };
        spec = spec.with_workspace_consent(self.orchestrator.workspace_consent(&self.cwd));
        let size = crossterm::terminal::size().unwrap_or((80, 24));
        match PreparedNativeSession::spawn(&spec, native_id, &self.cwd, size) {
            Ok(prepared) => self.prepared_session = Some(prepared),
            Err(error) => {
                self.prepared_session = None;
                self.status = format!("Claude prewarm unavailable: {error:#}");
            }
        }
    }

    /// Whether a prompt can continue this provider's conversation without an
    /// interactive terminal.
    pub(super) fn can_continue(&self, _provider: ProviderId) -> bool {
        true
    }

    /// The model a continued turn would use. The provider's store does not say
    /// which model produced the restored turns, so this is the current selection
    /// mapped onto the chat's provider, never a claim about its history.
    pub(super) fn restored_model(&self, provider: ProviderId) -> ModelIdentity {
        let tier = self
            .conversation
            .selection
            .tier()
            .unwrap_or(ModelTier::Balanced);
        self.catalog
            .resolve(&SelectionMode::Provider { provider, tier }, provider)
            .map(|model| ModelIdentity {
                id: model.id,
                display_name: model.display_name,
            })
            .unwrap_or_else(|_| ModelIdentity {
                id: String::new(),
                display_name: "model pending".into(),
            })
    }

    /// The provider sessions behind this conversation, with the active primary last.
    ///
    /// Derived from the conversation rather than kept beside it: a conversation
    /// that failed over has two, and which providers have served it is something
    /// the conversation already knows. Nothing here is a second copy of that.
    pub(super) fn provider_sessions(&self) -> Vec<ProviderSessionEntry> {
        let mut sessions: Vec<_> = self
            .conversation
            .providers()
            .into_iter()
            .map(|provider| {
                let native_id = self.conversation.native_session(provider);
                ProviderSessionEntry {
                    provider,
                    native_id: native_id.map(str::to_owned),
                    title: compact_title(self.conversation.title(), 28),
                    status: match (native_id, self.can_continue(provider)) {
                        (None, _) => "resume unavailable",
                        (Some(_), false) => "read-only",
                        (Some(_), true) => "resumable",
                    }
                    .into(),
                    effort: self.effort_label(),
                    model: self
                        .conversation
                        .native_model(provider)
                        .cloned()
                        .unwrap_or_else(|| self.restored_model(provider)),
                }
            })
            .collect();
        // Active runs already own the provider-reported identity. Expose it as
        // soon as it arrives, without inventing a second conversation record.
        if let Some(active) = &self.active_run
            && let Some(index) = active.primary
            && let Some(Entry::Run(run)) = self.entries.get(index)
        {
            let native_id = run.session_id.clone();
            let title = if self.conversation.is_empty() {
                self.entries
                    .iter()
                    .rev()
                    .find_map(|entry| match entry {
                        Entry::User { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .unwrap_or_else(|| self.conversation.title())
            } else {
                self.conversation.title()
            };
            let session = ProviderSessionEntry {
                provider: run.provider,
                native_id: native_id.clone(),
                title: compact_title(title, 28),
                status: if native_id.is_some() {
                    "running"
                } else {
                    "starting"
                }
                .into(),
                effort: self.effort_label(),
                model: run
                    .root
                    .model
                    .clone()
                    .unwrap_or_else(|| self.restored_model(run.provider)),
            };
            if let Some(index) = sessions
                .iter()
                .position(|entry| entry.provider == run.provider)
            {
                sessions.remove(index);
            }
            sessions.push(session);
        }
        sessions
    }

    pub(super) fn sessions_line(&self, width: u16) -> Line<'static> {
        let sessions = self.provider_sessions();
        if sessions.is_empty() {
            return Line::styled(
                " sessions · no resumable provider chat yet",
                Style::default().fg(theme().text_subtle),
            );
        }
        let mut spans = vec![Span::styled(
            if self.composer_focus == ComposerFocus::Sessions {
                " ↑  "
            } else {
                " ↓  "
            },
            Style::default().fg(theme().text_subtle),
        )];
        for index in 0..sessions.len() {
            let selected = index == self.session_selection;
            let label = if selected { "●" } else { "○" };
            let style = if selected && self.composer_focus == ComposerFocus::Sessions {
                Style::default()
                    .fg(theme().primary)
                    .add_modifier(Modifier::BOLD)
            } else if selected {
                Style::default().fg(theme().text_muted)
            } else {
                Style::default().fg(theme().text_subtle)
            };
            spans.push(Span::styled(label, style));
            spans.push(Span::raw(" "));
        }
        let session = &sessions[self.session_selection.min(sessions.len() - 1)];
        let matches_slot = |held: &PreparedNativeSession| {
            session
                .native_id
                .as_deref()
                .is_some_and(|native_id| held.matches(session.provider, native_id))
        };
        // A session the user stepped away from reads as "detached" and takes
        // priority over any prewarm status — it is the live one they can return to.
        let is_detached = self.detached_session.as_ref().is_some_and(matches_slot);
        let native_unavailable = self.native_session_error(session).is_some();
        let session_status = if native_unavailable {
            "Ducky only"
        } else if is_detached {
            "detached"
        } else {
            self.prepared_session
                .as_ref()
                .filter(|prepared| matches_slot(prepared))
                .map_or(session.status.as_str(), |prepared| {
                    if prepared.ready() { "ready" } else { "warming" }
                })
        };
        if width < 90 {
            let hint = if self.composer_focus != ComposerFocus::Sessions {
                " · F3 choose".into()
            } else if native_unavailable {
                " · continue in Ducky".into()
            } else if session.status == "running" {
                format!(" · Enter takes over · {DETACH_KEY} returns")
            } else if session.status == "starting" {
                " · waiting for session ID".into()
            } else if is_detached {
                format!(" · Enter returns · {DETACH_KEY} detaches")
            } else {
                format!(" · Enter resume · {DETACH_KEY} returns")
            };
            spans.extend([
                Span::styled(
                    format!(" {}", provider_title(session.provider)),
                    Style::default().fg(theme().primary),
                ),
                Span::raw(format!(" · {session_status}")),
                Span::styled(hint, Style::default().fg(theme().text_subtle)),
            ]);
            return Line::from(spans);
        }
        spans.extend([
            Span::styled(
                format!(" {}", session.title),
                Style::default().fg(theme().primary),
            ),
            Span::raw(format!(
                " · {} · {} · {}",
                session_status,
                session.effort,
                provider_title(session.provider)
            )),
            Span::styled(
                if self.composer_focus != ComposerFocus::Sessions {
                    "   F3 choose".into()
                } else if native_unavailable {
                    "   continue in Ducky".into()
                } else if session.status == "running" {
                    format!("   ←/→ choose · Enter takes over · {DETACH_KEY} returns")
                } else if session.status == "starting" {
                    "   ←/→ choose · waiting for session ID".into()
                } else if is_detached {
                    format!("   ←/→ choose · Enter returns · {DETACH_KEY} detaches")
                } else {
                    format!("   ←/→ choose · Enter resume · {DETACH_KEY} returns to Ducky")
                },
                Style::default().fg(theme().text_subtle),
            ),
        ]);
        Line::from(spans)
    }
}
