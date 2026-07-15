//! The provider-native session strip, and handing the terminal to a provider CLI.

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
    pub(super) async fn open_latest_session(
        &mut self,
        requested: Option<ProviderId>,
        terminal: &mut DefaultTerminal,
    ) {
        let index = self
            .provider_sessions()
            .iter()
            .rposition(|session| requested.is_none_or(|provider| session.provider == provider));
        let Some(index) = index else {
            self.status_card(
                "Provider session",
                requested.map_or_else(
                    || "No completed provider session is available yet.".into(),
                    |provider| format!("No completed {provider} session is available yet."),
                ),
            );
            return;
        };
        self.session_selection = index;
        self.open_session_at(index, terminal).await;
    }

    pub(super) async fn open_session_at(&mut self, index: usize, terminal: &mut DefaultTerminal) {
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
        let spec = match self.orchestrator.resume_session(
            session.provider,
            native_id,
            &session.model.id,
            &session.model.display_name,
        ) {
            Ok(spec) => spec,
            Err(error) => {
                self.status_card("Provider session unavailable", format!("{error:#}"));
                return;
            }
        };
        if spec.provider == ProviderId::Gemini && self.gemini_resume_supported == Some(false) {
            self.status_card(
                "Provider session unavailable",
                "The installed Gemini CLI does not support exact session resume. Upgrade Gemini CLI, then run `ducky providers doctor`.",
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
        if spec.provider == ProviderId::Claude && !detached_matches && !prepared_matches {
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
        let _ = terminal.draw(|frame| self.draw(frame));

        // Prefer a live session the user detached from, then a prewarm, then a
        // cold launch. A detach outcome always parks the session in the dedicated
        // slot so it survives the Ducky work the user came back to do.
        let result = if detached_matches {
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

        let synced = match &result {
            Ok(outcome)
                if matches!(outcome, SessionOutcome::Detached)
                    || matches!(outcome, SessionOutcome::Exited(status) if status.success()) =>
            {
                match self
                    .sync_native_session(session.provider, native_id.to_owned())
                    .await
                {
                    Ok(turns) => turns,
                    Err(error) => {
                        self.status_card(
                            "Provider conversation not refreshed",
                            format!(
                                "Returned from {} but could not read its updated chat: {error:#}",
                                session.provider
                            ),
                        );
                        0
                    }
                }
            }
            _ => 0,
        };

        match result {
            Ok(SessionOutcome::Detached) => {
                self.status = format!("detached from {} session", spec.provider);
                self.status_card(
                    "Provider session detached",
                    format!(
                        "“{}” is still running in {} / {}. Select it and press Enter to return; {DETACH_KEY} detaches again.{}",
                        session.title,
                        spec.provider,
                        spec.model.display_name,
                        if synced == 0 {
                            String::new()
                        } else {
                            format!(" Synced {synced} native turn(s).")
                        }
                    ),
                );
                // The live session is parked in its own slot; the prewarm slot is
                // untouched, so there is nothing to re-warm here.
                self.resume_ducky_screen(terminal);
                return;
            }
            Ok(SessionOutcome::Exited(status)) if status.success() => {
                self.status = format!("returned from {} session", spec.provider);
                self.status_card(
                    "Provider session closed",
                    format!(
                        "Returned from “{}” in {} / {}.{}",
                        session.title,
                        spec.provider,
                        spec.model.display_name,
                        if synced == 0 {
                            String::new()
                        } else {
                            format!(" Synced {synced} native turn(s).")
                        }
                    ),
                );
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
        if session.provider == ProviderId::Claude {
            self.prewarm_session(index);
        }
        self.resume_ducky_screen(terminal);
    }

    pub(super) fn resume_ducky_screen(&self, terminal: &mut DefaultTerminal) {
        // Never leave the alternate screen here: doing so exposes the shell for
        // a frame. Hold terminal rendering while Ducky reasserts raw/alternate
        // mode and paints its complete replacement frame.
        let mut stdout = std::io::stdout();
        let _ = execute!(stdout, BeginSynchronizedUpdate);
        *terminal = ratatui::init();
        for _ in 0..8 {
            if !event::poll(Duration::ZERO).unwrap_or(false) {
                break;
            }
            let _ = event::read();
        }
        let _ = terminal.draw(|frame| self.draw(frame));
        let _ = execute!(stdout, EndSynchronizedUpdate);
    }

    pub(super) fn prewarm_session(&mut self, index: usize) {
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
        let Ok(spec) = self.orchestrator.resume_session(
            session.provider,
            native_id,
            &session.model.id,
            &session.model.display_name,
        ) else {
            return;
        };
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
    /// interactive terminal. Gemini only gained an exact `--resume` recently, so
    /// an older installation is reported rather than silently starting a new
    /// conversation under the restored transcript.
    pub(super) fn can_continue(&self, provider: ProviderId) -> bool {
        provider != ProviderId::Gemini || self.gemini_resume_supported == Some(true)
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

    /// The provider sessions behind this conversation, oldest first.
    ///
    /// Derived from the conversation rather than kept beside it: a conversation
    /// that failed over has two, and which providers have served it is something
    /// the conversation already knows. Nothing here is a second copy of that.
    pub(super) fn provider_sessions(&self) -> Vec<ProviderSessionEntry> {
        self.conversation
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
            .collect()
    }

    pub(super) fn sessions_line(&self) -> Line<'static> {
        let sessions = self.provider_sessions();
        if sessions.is_empty() {
            return Line::styled(
                " sessions · no resumable provider chat yet",
                Style::default().fg(Color::DarkGray),
            );
        }
        let mut spans = vec![Span::styled(
            if self.composer_focus == ComposerFocus::Sessions {
                " ↑  "
            } else {
                " ↓  "
            },
            Style::default().fg(Color::DarkGray),
        )];
        for index in 0..sessions.len() {
            let selected = index == self.session_selection;
            let label = if selected { "●" } else { "○" };
            let style = if selected && self.composer_focus == ComposerFocus::Sessions {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else if selected {
                Style::default().fg(Color::Gray)
            } else {
                Style::default().fg(Color::DarkGray)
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
        let is_detached = self.detached_session.as_ref().is_some_and(&matches_slot);
        let session_status = if is_detached {
            "detached"
        } else {
            self.prepared_session
                .as_ref()
                .filter(|prepared| matches_slot(prepared))
                .map_or(session.status.as_str(), |prepared| {
                    if prepared.ready() { "ready" } else { "warming" }
                })
        };
        spans.extend([
            Span::styled(
                format!(" {}", session.title),
                Style::default().fg(Color::Cyan),
            ),
            Span::raw(format!(
                " · {} · {} · {}",
                session_status,
                session.effort,
                provider_title(session.provider)
            )),
            Span::styled(
                if self.composer_focus != ComposerFocus::Sessions {
                    String::new()
                } else if is_detached {
                    format!("   ←/→ choose · Enter returns · {DETACH_KEY} detaches")
                } else {
                    format!("   ←/→ choose · Enter resume · {DETACH_KEY} returns to Ducky")
                },
                Style::default().fg(Color::DarkGray),
            ),
        ]);
        Line::from(spans)
    }
}
