//! Restoring a past conversation from a provider's own store.

use super::*;

/// Chats listed per provider. A long-lived provider store holds thousands of
/// conversations; the picker only needs the recent ones to stay useful.
pub(super) const HISTORY_LIMIT_PER_PROVIDER: usize = 50;

/// One chat in the resume picker: when it last changed, whose chat it is, what
/// it was about, and — when the list spans directories — where it happened.
pub(super) fn chat_row(chat: &Restorable, width: u16, directory_only: bool) -> Line<'static> {
    let age = relative_time(chat.updated_at(), Utc::now());
    // Ducky's own conversations wear Ducky's name, not a provider's: the providers
    // that served it are a fact *about* the conversation, and they are said in the
    // note at the end of the row rather than in the column that says whose it is.
    let owner = match chat {
        Restorable::Ducky(_) => ("ducky".to_owned(), theme().warning),
        Restorable::Provider(chat) => (
            provider_title(chat.provider).to_owned(),
            provider_color(chat.provider),
        ),
    };
    let mut spans = vec![
        Span::styled(
            format!("{age:>7}  "),
            Style::default().fg(theme().text_subtle),
        ),
        Span::styled(format!("{:<7}", owner.0), Style::default().fg(owner.1)),
    ];
    let note = match chat {
        Restorable::Ducky(conversation) => Some(format!(
            "{} turn{} · {}",
            conversation.turns,
            if conversation.turns == 1 { "" } else { "s" },
            conversation
                .providers
                .iter()
                .map(|provider| provider_title(*provider))
                .collect::<Vec<_>>()
                .join(" → "),
        )),
        Restorable::Provider(chat) => match (directory_only, chat.working_directory.as_ref()) {
            (false, Some(directory)) => Some(compact_title(&directory.to_string_lossy(), 24)),
            _ => None,
        },
    };
    // Reserve the columns already spent so a narrow terminal clips the title
    // instead of wrapping the row.
    let spent = 7 + 2 + 7 + 2;
    let title_width = usize::from(width)
        .saturating_sub(spent + note.as_ref().map_or(0, |value| value.chars().count() + 2))
        .max(16);
    spans.push(Span::raw(compact_title(chat.title(), title_width)));
    if let Some(note) = note {
        spans.push(Span::styled(
            format!("  {note}"),
            Style::default().fg(theme().text_subtle),
        ));
    }
    Line::from(spans)
}

/// The transcript a conversation draws as: each turn's prompt, then the runs
/// that answered it.
///
/// The inverse of `record_turn`, and the reason a restored prompt knows which
/// turn it is — built from the turns, every one of them has one. Live, a prompt
/// only learns its turn once a turn is recorded for it, and a prompt whose turn
/// failed never learns at all. See [`Entry::User::turn`].
pub(super) fn entries_of(conversation: &Conversation) -> Vec<Entry> {
    conversation
        .turns
        .iter()
        .enumerate()
        .flat_map(|(index, turn)| {
            // `turn.at` carries the time forward when the record has one, and
            // stays empty when it does not — a conversation rebuilt from a
            // provider's own store was had at a time nobody wrote down.
            std::iter::once(Entry::User {
                text: turn.prompt.clone(),
                images: turn.images.clone(),
                at: turn.at,
                turn: Some(index),
            })
            .chain(
                turn.runs
                    .iter()
                    .cloned()
                    .map(|run| Entry::Run(Box::new(run))),
            )
        })
        .collect()
}

/// A compact age such as `3m`, `2h`, or `5d`. A chat with a clock-skewed future
/// timestamp reads as `now` rather than a negative age.
pub(super) fn relative_time(moment: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = now.signed_duration_since(moment).num_seconds();
    match seconds {
        ..60 => "now".into(),
        60..3_600 => format!("{}m", seconds / 60),
        3_600..86_400 => format!("{}h", seconds / 3_600),
        86_400..2_592_000 => format!("{}d", seconds / 86_400),
        _ => format!("{}mo", seconds / 2_592_000),
    }
}
impl<'a> App<'a> {
    /// `/resume [provider]`: open the picker over the transcript and start
    /// listing.
    ///
    /// Ducky's own conversations come from its own store, which is local and
    /// answers at once. The providers' stores are read off the UI thread, so a
    /// history of thousands of chats never blocks input.
    pub(super) fn open_resume_picker(&mut self, provider: Option<ProviderId>) {
        self.panel = None;
        let mut picker = ResumePicker::loading_all(provider, self.cwd.clone());
        picker.present_conversations(self.stored_conversations(&picker.scope()));
        self.scan_history(picker.scope());
        self.resume_picker = Some(picker);
        self.status = "listing chats".into();
    }

    /// Ducky's own conversations for the scope in force. A store that cannot be
    /// read costs the user the Ducky conversations, not the picker.
    pub(super) fn stored_conversations(&self, scope: &HistoryScope) -> Vec<ConversationSummary> {
        let cwd = match scope {
            HistoryScope::Directory(directory) => Some(directory.as_path()),
            HistoryScope::Anywhere => None,
        };
        self.orchestrator
            .recent_conversations(cwd, i64::MAX as usize)
            .unwrap_or_default()
    }

    pub(super) fn scan_history(&mut self, scope: HistoryScope) {
        if let Some(scan) = self.history_scan.take() {
            scan.abort();
        }
        let history = self.native_history.clone();
        self.history_scan = Some(tokio::task::spawn_blocking(move || {
            history.list(&scope, HISTORY_LIMIT_PER_PROVIDER)
        }));
    }

    pub(super) async fn finish_history_scan(&mut self) -> bool {
        let Some(scan) = self.history_scan.take_if(|scan| scan.is_finished()) else {
            return false;
        };
        let Some(picker) = self.resume_picker.as_mut() else {
            return false;
        };
        match scan.await {
            Ok(chats) => {
                self.status = format!("{} chat(s) available", chats.len());
                picker.present(chats);
            }
            Err(error) if error.is_cancelled() => return false,
            Err(error) => picker.fail(format!("could not read provider history: {error}")),
        }
        true
    }

    pub(super) async fn resume_key(&mut self, key: KeyEvent) {
        let Some(picker) = self.resume_picker.as_mut() else {
            return;
        };
        match picker.handle_key(key) {
            PickerAction::Close => {
                self.resume_picker = None;
                if let Some(scan) = self.history_scan.take() {
                    scan.abort();
                }
                self.status = "ready".into();
            }
            PickerAction::Rescan(scope) => {
                let conversations = self.stored_conversations(&scope);
                if let Some(picker) = self.resume_picker.as_mut() {
                    picker.present_conversations(conversations);
                }
                self.scan_history(scope);
            }
            PickerAction::Restore(chat) => {
                self.resume_picker = None;
                match *chat {
                    Restorable::Ducky(conversation) => {
                        self.restore_conversation(&conversation.id).await
                    }
                    Restorable::Provider(chat) => self.restore_chat(chat).await,
                }
            }
            PickerAction::Ignored | PickerAction::Redraw => {}
        }
    }

    /// Picks a Ducky conversation back up exactly where it was left.
    ///
    /// Unlike a provider's chat, this restores the *state*, not just the words:
    /// the runs with their tools and sub-agents, which providers hold which
    /// sessions behind it, and the settings it was being had under.
    pub(super) async fn restore_conversation(&mut self, id: &str) {
        let conversation = match self.orchestrator.load_conversation(id) {
            Ok(conversation) => conversation,
            Err(error) => {
                self.status_card(
                    "Conversation unavailable",
                    format!("Could not read the stored conversation: {error:#}"),
                );
                return;
            }
        };
        if conversation.worktree.is_some() {
            self.status = "choose the session checkout".into();
            self.workspace_dialog = Some(workspace::WorkspaceDialog {
                conversation,
                selection: 0,
                error: None,
            });
            return;
        }
        self.apply_restored_conversation(conversation).await;
    }

    pub(super) async fn apply_restored_conversation(&mut self, conversation: Conversation) {
        if !conversation.cwd.is_dir() {
            self.status_card(
                "Conversation directory unavailable",
                format!(
                    "This session belongs to {}. Restore its project directory before continuing.",
                    conversation.cwd.display()
                ),
            );
            return;
        }
        // The session being left behind: if nothing was said in it, its
        // checkout goes with it. Not when it is this very conversation being
        // reopened — that would pull the worktree out from under the restore.
        if conversation.id != self.conversation.id {
            self.discard_unused_worktree().await;
        }
        self.cwd = conversation.cwd.clone();
        self.workspace_ready = true;
        self.reset_draft();
        self.queued.clear();
        self.files.clear();
        self.pastes.clear();
        self.image_pastes.clear();
        self.checkpoint = None;
        self.changed = None;
        self.focused = None;
        self.transcript_selection.borrow_mut().take();
        self.scroll = ScrollState::Follow;
        // A prewarmed process — and any session the user detached from — belongs
        // to whichever chat was selected before, so neither survives the switch.
        self.prepared_session = None;
        self.detached_session = None;
        self.entries = entries_of(&conversation);
        self.session_input_tokens = 0;
        self.session_output_tokens = 0;
        for run in conversation.turns.iter().flat_map(|turn| &turn.runs) {
            let usage = run.usage();
            self.session_input_tokens = self
                .session_input_tokens
                .saturating_add(usage.input_tokens)
                .saturating_add(usage.cache_tokens);
            self.session_output_tokens = self
                .session_output_tokens
                .saturating_add(usage.output_tokens);
        }
        let provider = conversation.last_provider();
        self.active_provider = provider;
        self.active_model = provider
            .and_then(|provider| conversation.native_model(provider))
            .cloned();
        self.reviewer_model = None;
        let turns = conversation.turns.len();
        let providers = conversation
            .providers()
            .iter()
            .map(|provider| provider_title(*provider).to_owned())
            .collect::<Vec<_>>()
            .join(" → ");
        self.conversation = conversation;
        self.session_selection = self
            .provider_sessions()
            .iter()
            .position(|session| Some(session.provider) == provider)
            .unwrap_or_default();
        self.status_card(
            "Conversation restored",
            format!(
                "{turns} turn(s) · {providers}\nYour next message continues it. The settings it was running under — provider, model, effort, and approval mode — came back with it.",
            ),
        );
        self.status = "conversation restored".into();
        self.activity = format!(
            "Primary: {} · restored conversation  ·  Sub-agents: {}",
            provider.map_or_else(|| "idle".into(), |provider| provider.to_string()),
            if self.conversation.subagents {
                "enabled"
            } else {
                "off"
            }
        );
        self.check_workspace_trust();
        self.prewarm_session(self.session_selection);
    }

    /// Replace the Ducky transcript with a provider's stored conversation and
    /// point the next prompt at it.
    pub(super) async fn restore_chat(&mut self, chat: ChatSummary) {
        let selection = match self
            .conversation
            .selection_for_provider_restore(chat.provider)
        {
            Ok(selection) => selection,
            Err(reason) => {
                self.status_card("Provider selection conflict", reason);
                return;
            }
        };
        let loaded = tokio::task::spawn_blocking({
            let chat = chat.clone();
            let history = self.native_history.clone();
            move || history.load(&chat)
        })
        .await;
        let transcript = match loaded {
            Ok(Ok(transcript)) => transcript,
            Ok(Err(error)) => {
                self.status_card(
                    "Chat unavailable",
                    format!("Could not read the {} chat: {error:#}", chat.provider),
                );
                return;
            }
            Err(error) => {
                self.status_card(
                    "Chat unavailable",
                    format!("Loading was cancelled: {error}"),
                );
                return;
            }
        };

        let directory = transcript
            .summary
            .working_directory
            .clone()
            .unwrap_or_else(|| self.cwd.clone());
        if !directory.is_dir() {
            self.status_card("Chat directory unavailable", format!("The provider recorded {} for this chat. Restore its project directory before continuing.", directory.display()));
            return;
        }
        self.cwd = directory;
        // This native chat already owns its provider session and directory.
        // It must never allocate a fresh worktree on its next prompt.
        self.workspace_ready = true;
        self.queued.clear();
        self.files.clear();
        self.pastes.clear();
        self.image_pastes.clear();
        self.checkpoint = None;
        self.changed = None;
        self.focused = None;
        self.transcript_selection.borrow_mut().take();
        self.scroll = ScrollState::Follow;
        self.reset_draft();
        // A prewarmed process — and any session the user detached from — belongs
        // to whichever chat was selected before, so neither survives the switch.
        self.prepared_session = None;
        self.detached_session = None;
        self.session_input_tokens = 0;
        self.session_output_tokens = 0;
        // The provider's store keeps what was said, not the tools or sub-agents
        // that produced it, so the conversation this becomes is prose. From here
        // on it is an ordinary Ducky conversation: it is stored whole, and the
        // turns Ducky adds to it do keep their trees.
        let mut conversation = Conversation::from_provider_chat(&transcript, self.cwd.clone());
        conversation.selection = selection;
        conversation.approval = self.conversation.approval;
        conversation.subagents = self.conversation.subagents;
        conversation.review = self.conversation.review;
        self.entries = entries_of(&conversation);

        let continuable = self.can_continue(chat.provider);
        self.active_provider = Some(chat.provider);
        self.active_model = None;
        self.reviewer_model = None;
        self.conversation = conversation;
        self.session_selection = self.provider_sessions().len().saturating_sub(1);

        let mut notes = vec![format!(
            "Restored {} turn(s) from {} · {}",
            self.conversation.turns.len(),
            provider_title(chat.provider),
            chat.title
        )];
        if transcript.truncated {
            notes.push(format!(
                "Only the most recent turns are shown. {} still holds the whole conversation.",
                provider_title(chat.provider)
            ));
        }
        notes.push(if continuable {
            "Your next message continues this conversation in the provider, which supplies its own context. Enter on the chat below opens it in the provider's own CLI.".into()
        } else {
            format!(
                "The installed {} CLI cannot continue a conversation non-interactively, so your next message would start a new one. Press Enter on the chat below to continue it in {}'s own CLI instead.",
                provider_title(chat.provider),
                provider_title(chat.provider)
            )
        });
        self.status_card("Chat restored", notes.join("\n"));
        self.status = format!("resumed {} chat", chat.provider);
        self.activity = format!(
            "Primary: {} · restored conversation  ·  Sub-agents: {}",
            chat.provider,
            if self.conversation.subagents {
                "enabled"
            } else {
                "off"
            }
        );
        self.check_workspace_trust();
        if chat.provider == ProviderId::Claude {
            self.prewarm_session(self.session_selection);
        }
    }

    /// Reloads one provider-native session after its CLI exits and appends only the
    /// messages Ducky did not already render.
    pub(super) async fn sync_native_session(
        &mut self,
        provider: ProviderId,
        native_id: String,
    ) -> Result<usize> {
        let previous_native_id = native_id.clone();
        let history = self.native_history.clone();
        let transcript = tokio::task::spawn_blocking(move || {
            let chat = history.find(provider, &native_id)?.ok_or_else(|| {
                anyhow::anyhow!("the native session was not found in recent provider history")
            })?;
            history.load(&chat)
        })
        .await
        .map_err(anyhow::Error::from)??;
        // A provider may migrate its own store while resuming. Its history
        // reader verifies the relationship before returning a canonical ID.
        let reassociated = self.conversation.reassociate_native_session(
            provider,
            &previous_native_id,
            &transcript.summary.native_id,
        );
        if reassociated {
            for entry in &mut self.entries {
                if let Entry::Run(run) = entry
                    && run.provider == provider
                    && run.session_id.as_deref() == Some(previous_native_id.as_str())
                {
                    run.session_id = Some(transcript.summary.native_id.clone());
                }
            }
            for native in [
                self.detached_session.as_mut(),
                self.prepared_session.as_mut(),
            ]
            .into_iter()
            .flatten()
            {
                native.reassociate(provider, &previous_native_id, &transcript.summary.native_id);
            }
        }
        let added = self.conversation.append_native_messages(&transcript);
        if added.is_empty() {
            if reassociated {
                self.save_conversation();
            }
            return Ok(0);
        }
        // These were just appended to the conversation, so they are its last
        // `added.len()` turns and each one knows which it is.
        let first = self.conversation.turns.len() - added.len();
        for (offset, turn) in added.iter().enumerate() {
            self.entries.push(Entry::User {
                text: turn.prompt.clone(),
                images: turn.images.clone(),
                at: turn.at,
                turn: Some(first + offset),
            });
            self.entries.extend(
                turn.runs
                    .iter()
                    .cloned()
                    .map(|run| Entry::Run(Box::new(run))),
            );
        }
        self.save_conversation();
        self.session_selection = self.provider_sessions().len().saturating_sub(1);
        Ok(added.len())
    }

    pub(super) fn draw_resume_picker(&self, frame: &mut Frame, picker: &ResumePicker, area: Rect) {
        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::default().style(
                Style::default()
                    .fg(theme().text)
                    .bg(theme().background_panel),
            ),
            area,
        );
        if area.width < MINIMUM_PANEL_WIDTH || area.height < MINIMUM_PANEL_HEIGHT {
            frame.render_widget(
                Paragraph::new("Terminal too small to restore a chat. Esc to close.")
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme().warning)),
                area,
            );
            return;
        }
        let scope = if picker.directory_only() {
            "this directory"
        } else {
            "every directory"
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme().primary))
            .title(Span::styled(
                format!(
                    " Restore a chat · {} · {scope} ",
                    picker.provider().map_or("all providers", provider_title)
                ),
                Style::default()
                    .fg(theme().primary)
                    .add_modifier(Modifier::BOLD),
            ))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let [search, content, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(inner);

        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("Search ", Style::default().fg(theme().text_subtle)),
                Span::raw(picker.filter().to_owned()),
                Span::styled("▏", Style::default().fg(theme().primary)),
            ])),
            search,
        );

        let chats = picker.visible();
        if let Some(error) = picker.error() {
            frame.render_widget(
                Paragraph::new(error.to_owned())
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme().warning)),
                content,
            );
        } else if picker.loading_now() && chats.is_empty() {
            frame.render_widget(
                Paragraph::new(format!("{} reading provider history…", self.spinner()))
                    .style(Style::default().fg(theme().text_subtle)),
                content,
            );
        } else if chats.is_empty() {
            frame.render_widget(
                Paragraph::new(
                    "No stored chat matches. Ctrl-A widens the search to every directory.",
                )
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(theme().text_subtle)),
                content,
            );
        } else {
            let items = chats
                .iter()
                .map(|chat| ListItem::new(chat_row(chat, content.width, picker.directory_only())))
                .collect::<Vec<_>>();
            let mut state = ListState::default().with_selected(Some(picker.selection()));
            frame.render_stateful_widget(
                List::new(items).highlight_style(
                    Style::default()
                        .fg(theme().primary)
                        .add_modifier(Modifier::BOLD),
                ),
                content,
                &mut state,
            );
        }

        frame.render_widget(
            Paragraph::new(Span::styled(
                "↑/↓ select · Enter restore · Ctrl-A scope · type to filter · Esc close",
                Style::default().fg(theme().text_subtle),
            )),
            footer,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restorable_chat_shows_its_age_and_survives_a_narrow_terminal() {
        let now = chrono::Utc::now();
        assert_eq!(relative_time(now, now), "now");
        assert_eq!(relative_time(now - chrono::Duration::minutes(5), now), "5m");
        assert_eq!(relative_time(now - chrono::Duration::hours(9), now), "9h");
        assert_eq!(relative_time(now - chrono::Duration::days(3), now), "3d");
        assert_eq!(
            relative_time(now + chrono::Duration::hours(1), now),
            "now",
            "a clock-skewed timestamp never reads as a negative age"
        );

        let chat = Restorable::Provider(ChatSummary {
            provider: ProviderId::Claude,
            native_id: "abc".into(),
            title: "Implement the resume feature across every provider".into(),
            working_directory: Some(PathBuf::from("/work/app")),
            updated_at: now - chrono::Duration::hours(2),
            source: PathBuf::from("/tmp/abc.jsonl"),
        });

        let narrow = chat_row(&chat, 30, false).to_string();
        assert!(narrow.contains("2h"), "{narrow}");
        assert!(narrow.contains("Claude"), "{narrow}");
        assert!(narrow.contains('…'), "the title is clipped, not wrapped");
        assert!(
            !chat_row(&chat, 100, true).to_string().contains("/work/app"),
            "a directory-scoped listing does not repeat the directory on every row"
        );
        assert!(
            chat_row(&chat, 100, false)
                .to_string()
                .contains("/work/app"),
            "a listing spanning directories says where each chat happened"
        );
    }

    /// A Ducky conversation says what a provider chat cannot: how much of it
    /// there is, and that it moved between providers.
    #[test]
    fn a_ducky_conversation_shows_its_length_and_the_providers_that_served_it() {
        let conversation = Restorable::Ducky(ConversationSummary {
            id: "abc".into(),
            title: "Fix the parser".into(),
            turns: 3,
            providers: vec![ProviderId::Codex, ProviderId::Claude],
            cwd: PathBuf::from("/work/app"),
            updated_at: Utc::now() - chrono::Duration::minutes(20),
        });

        let row = chat_row(&conversation, 100, true).to_string();

        assert!(row.contains("ducky"), "{row}");
        assert!(row.contains("Fix the parser"), "{row}");
        assert!(row.contains("3 turns"), "{row}");
        assert!(
            row.contains("Codex → Claude"),
            "a conversation that failed over says so: {row}"
        );
    }
}
