//! One turn: sending it, watching it stream, and settling it when it ends.

use super::screen::Screen;
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RunPhase {
    Routing,
    Working {
        role: RunRole,
        provider: ProviderId,
        model: String,
        reviewer: Option<ProviderId>,
    },
}

/// The turn currently in flight: what Ducky is doing, and which agent in the
/// transcript each provider's narration belongs to.
pub(super) struct ActiveRun {
    pub(super) phase: RunPhase,
    pub(super) started_at: Instant,
    pub(super) phase_started_at: Instant,
    /// Where in the transcript the primary's and the reviewer's runs live, so
    /// their events can be folded in as they arrive.
    pub(super) primary: Option<usize>,
    pub(super) reviewer: Option<usize>,
}

enum RunningInput {
    Continue,
    Cancel,
    Restart,
    Handoff(usize),
}

pub(super) enum ChatWait {
    Finished(Box<Result<ChatResult>>),
    Cancelled,
    Restart,
    Handoff(super::session::ProviderSessionEntry),
}

/// The message a trust question interrupted, ready to be resent once answered.
pub(super) struct PendingPrompt {
    pub(super) input: String,
    pub(super) images: Vec<crate::provider::ImageAttachment>,
    pub(super) draft: String,
}
impl<'a> App<'a> {
    pub(super) async fn submit(&mut self, screen: &mut dyn Screen) -> Result<()> {
        let input = self.input.trim().to_owned();
        self.reset_draft();
        self.composer_focus = ComposerFocus::Input;
        self.dispatch(input, screen).await
    }

    /// Send one message, whoever composed it. Split from [`App::submit`] so a
    /// message queued during an earlier turn can be sent without disturbing the
    /// composer — the user may already be drafting the next one, and that draft
    /// is not this message.
    pub(super) async fn dispatch(&mut self, input: String, screen: &mut dyn Screen) -> Result<()> {
        // A chip stands in for its paste only while the message is being
        // written. What goes to the provider — and into the transcript, which is
        // the record of what was asked — is the text itself. Done here rather
        // than in `submit` so that a message queued behind a running turn keeps
        // its chip until the moment it is sent, and can be taken back into the
        // composer (Ctrl+Q) as the user left it.
        let draft = input.clone();
        let input = self.expand_pastes(&input);
        let (input, images) = self.expand_images(&input);
        if input.is_empty() {
            return Ok(());
        }
        if input.starts_with('/') {
            self.command(&input, screen).await;
            return Ok(());
        }
        self.prepare_workspace().await;
        if let Some(origin) = &self.conversation.native_origin {
            match self
                .conversation
                .selection_for_provider_restore(origin.provider)
            {
                Ok(selection) => self.conversation.selection = selection,
                Err(reason) => {
                    self.cursor = draft.chars().count();
                    self.input = draft;
                    self.status_card("Provider selection conflict", reason);
                    return Ok(());
                }
            }
        }
        // A new Ducky task supersedes the idle native-session preview. This
        // keeps background work bounded to a single useful process.
        self.prepared_session = None;
        // Sending is asking to watch. Someone who had scrolled up to re-read
        // something and then typed a new message would otherwise stay pinned
        // where they were — the turn streams in below the screen, the transcript
        // sits frozen on old text for the whole run, and it only snaps to the
        // answer once the turn ends and the scroll resets.
        self.transcript_selection.borrow_mut().take();
        self.scroll = ScrollState::Follow;
        let mut entry = Entry::sent(input.clone());
        if let Entry::User {
            images: attachments,
            ..
        } = &mut entry
        {
            *attachments = images.clone();
        }
        self.entries.push(entry);
        // The prompt itself is not built here. Whether the lead is resumed or
        // handed the conversation as text depends on which provider ends up
        // serving the turn, and that is not known until it is routed — nor
        // final, if the first one turns out to be out of quota.
        self.send(
            PendingPrompt {
                input,
                images,
                draft,
            },
            screen,
        )
        .await
    }

    /// Send the next message queued while a turn was running, now that the
    /// provider is free. Returns whether it sent one, so the caller knows to
    /// redraw.
    ///
    /// One per call: dispatching it runs a whole turn, and anything queued while
    /// *that* turn runs is sent by the next call, so the queue drains in order
    /// one turn at a time. A modal waiting on the user — a trust or approval
    /// question — comes first: its answer can decide whether anything is sent at
    /// all.
    pub(super) async fn send_queued(&mut self, screen: &mut dyn Screen) -> Result<bool> {
        if self.queued.is_empty()
            || self.active_run.is_some()
            || self.trust_dialog.is_some()
            || self.interaction_dialog.is_some()
            || self.resume_picker.is_some()
            || self.workspace_dialog.is_some()
        {
            return Ok(false);
        }
        // The first message that is *waiting to go*, not simply the first one:
        // a stash sitting at the head of the strip is a parked draft, and it
        // must not block the queue behind it — nor go out itself.
        let Some(next) = self.queued.iter().position(|pending| pending.send) else {
            return Ok(false);
        };
        let next = self.queued.remove(next);
        self.dispatch(next.text, screen).await?;
        Ok(true)
    }

    /// Runs one turn, and puts a trust question to the user instead if a
    /// provider needs this directory vouched for first.
    ///
    /// The message rides along on the question, so answering it sends the turn
    /// the user already asked for rather than making them retype it.
    pub(super) async fn send(
        &mut self,
        pending: PendingPrompt,
        screen: &mut dyn Screen,
    ) -> Result<()> {
        if self.workspace_trust_required && self.orchestrator.workspace_consent(&self.cwd).is_none()
        {
            if self.orchestrator.directory_trust(&self.cwd) == Some(Trust::Untrusted) {
                self.set_draft(pending.draft);
                self.status_card(
                    "Workspace not trusted",
                    preflight::workspace_request(&self.cwd).declined(),
                );
            } else {
                self.open_trust_dialog(preflight::workspace_request(&self.cwd), Some(pending));
            }
            return Ok(());
        }
        // Native CLIs own a writer lease on their thread. Reap them before
        // resuming that same conversation through Ducky's transport.
        self.prepared_session = None;
        self.detached_session = None;
        self.status = "routing request".into();
        self.activity =
            "Primary: selecting provider/model  ·  Sub-agent: pending task classification".into();
        let first_entry = self.entries.len();
        let started = Instant::now();
        // What the files look like before a provider is let at them. Here rather
        // than in `dispatch` because this is the last place before one actually
        // runs — a turn stopped by the trust question never reaches it, and a
        // checkpoint for a turn that never happened is a checkpoint that goes
        // stale waiting.
        self.checkpoint = rewind::checkpoint(&self.cwd).await;
        match self
            .wait_for_chat(pending.input.clone(), &pending.images, screen)
            .await?
        {
            ChatWait::Finished(result) if result.is_ok() => {
                let result = (*result)?;
                self.capture_changes().await;
                self.finish_chat(result, pending.input, &pending.images, first_entry);
                self.notify_turn_ended(started, "finished");
            }
            ChatWait::Finished(result) => {
                let error = result.err().expect("success handled above");
                match error.downcast_ref::<TrustRequest>() {
                    // Not a failure: nothing was spent. Either the user has a
                    // question to answer, or they already answered it and this
                    // provider cannot work here — which is an outcome, not a crash.
                    Some(request) => {
                        if self.orchestrator.directory_trust(&self.cwd) == Some(Trust::Untrusted) {
                            self.status_card("Directory not trusted", request.declined());
                            self.activity = "Primary: idle".into();
                            self.status = "nothing was sent".into();
                        } else {
                            self.open_trust_dialog(request.clone(), Some(pending));
                        }
                    }
                    None => {
                        if !pending.images.is_empty() && self.input.is_empty() {
                            self.set_draft(pending.draft);
                        }
                        // The card says what to do about it, not only what went
                        // wrong. A failure whose only remedy is retyping the prompt
                        // is a failure that reads as a dead end, and moving the work
                        // to another subscription is the whole reason Ducky is here.
                        self.status_card(
                            "Request failed",
                            format!(
                                "{error:#}\n\n\
                             /retry sends it again · /retry {} sends it to somebody else",
                                self.other_provider()
                            ),
                        );
                        self.activity =
                            "Request failed · see the runs below for each agent's outcome".into();
                        self.status = "failed".into();
                        self.notify_turn_ended(started, "failed");
                    }
                }
            }
            ChatWait::Handoff(target) => {
                // The streaming future (and its process group) has been dropped
                // before a native CLI is allowed to resume the same writer.
                self.capture_changes().await;
                self.record_turn(pending.input, &pending.images, first_entry);
                self.activity = "Native CLI takeover · streaming request stopped".into();
                if let Some(index) = self.provider_sessions().iter().position(|session| {
                    session.provider == target.provider && session.native_id == target.native_id
                }) {
                    self.session_selection = index;
                    self.open_session_at(index, screen).await;
                }
            }
            ChatWait::Restart => unreachable!("restarts are handled inside wait_for_chat"),
            // Cancelled turns say nothing: the user stopped this one themselves,
            // so they are at the keyboard and already know.
            ChatWait::Cancelled => {
                self.status_card("Request cancelled", "The provider process was stopped.");
                self.activity = "Request cancelled · active agents stopped".into();
                self.status = "cancelled".into();
            }
        }
        Ok(())
    }

    /// Read off disk what the turn just changed, before anything else touches it.
    ///
    /// Async, which is why it is here and not in `record_turn`: the answer comes
    /// from `git diff`, and it has to be asked for while the answer is still
    /// about this turn.
    async fn capture_changes(&mut self) {
        let Some((from, before)) = self.checkpoint.take() else {
            return; // no git here — see the trust dialog, which says so already
        };
        self.changed = rewind::changes_since(&self.cwd, &from, &before)
            .await
            .ok()
            .filter(|changes| !changes.is_empty());
    }

    /// Tell the user how a turn ended, when they have likely stopped watching.
    ///
    /// Best-effort by design: a terminal that ignores the escape, or a write
    /// that fails, must not turn a finished turn into a failed one.
    fn notify_turn_ended(&self, started: Instant, outcome: &str) {
        let elapsed = started.elapsed();
        if !self.orchestrator.config().interface.notify || elapsed < notify::QUIET_UNDER {
            return;
        }
        let _ = notify::notify(&format!("Ducky: {outcome} in {}", format_elapsed(elapsed)));
    }

    /// Close out a finished turn.
    ///
    /// The transcript already holds everything the agents said — it was folded
    /// in as it streamed — so nothing is appended here. What is left is the
    /// bookkeeping that only the completed run can settle: the model the
    /// provider actually used, its quota, its tokens, and the session id needed
    /// to resume it.
    pub(super) fn finish_chat(
        &mut self,
        result: ChatResult,
        input: String,
        images: &[crate::provider::ImageAttachment],
        first_entry: usize,
    ) {
        let requested = &result.primary_model.id;
        let streamed = self.entries[first_entry..].iter().rev().find_map(|entry| {
            if let Entry::Run(run) = entry
                && run.role == RunRole::Primary
            {
                Some((run.root.model.clone(), run.session_id.clone()))
            } else {
                None
            }
        });
        let metadata = extract_model_metadata(&result.primary, Some(requested));
        // A streamed model that differs from the routing suggestion is the
        // provider's answer. The raw log may not include the opening ACP reply.
        let actual = streamed
            .as_ref()
            .and_then(|(model, _)| model.clone())
            .filter(|model| model.id != *requested)
            .or(metadata.primary)
            .unwrap_or(ModelIdentity {
                id: requested.clone(),
                display_name: result.primary_model.display_name.clone(),
            });
        self.active_provider = Some(result.decision.lead);
        self.active_model = Some(actual.clone());
        self.update_run_quota(&result.primary);
        self.orchestrator.update_quota(&self.quota);
        if let Ok(sample) = self.orchestrator.usage_database().and_then(|ledger| {
            usage::capture_at(&ledger, &result.primary, Some(&actual.display_name))
        }) {
            self.capture_unstreamed_tokens(RunRole::Primary, &sample);
        }
        self.reload_usage();
        let native_id = streamed
            .and_then(|(_, session_id)| session_id)
            .or_else(|| extract_session_id(&result.primary));
        // The provider names the model it really used only once it is running,
        // and a sub-agent may have been given a different one. Correct the run
        // now that the whole stream has been seen.
        self.retitle_run(RunRole::Primary, &actual);
        self.name_session(RunRole::Primary, native_id);

        let review_failed = result
            .reviewer
            .as_ref()
            .is_some_and(|review| !review.success);
        if let Some(review) = result.reviewer {
            let provider = review.provider;
            if !review.success {
                self.status_card("Review failed", review.failure_text());
            }
            let requested = result.reviewer_model.as_ref().map(|m| m.id.as_str());
            let meta = extract_model_metadata(&review, requested);
            let model = meta.primary.or_else(|| {
                result.reviewer_model.map(|m| ModelIdentity {
                    id: m.id,
                    display_name: m.display_name,
                })
            });
            let named = model.as_ref().map(|model| model.display_name.clone());
            if let Ok(sample) = self
                .orchestrator
                .usage_database()
                .and_then(|ledger| usage::capture_at(&ledger, &review, named.as_deref()))
            {
                self.capture_unstreamed_tokens(RunRole::Reviewer, &sample);
            }
            self.reload_usage();
            self.update_run_quota(&review);
            self.orchestrator.update_quota(&self.quota);
            self.reviewer_model = model.clone();
            if let Some(model) = &model {
                self.retitle_run(RunRole::Reviewer, model);
            }
            self.activity = format!(
                "Primary: {} / {} · done  │  Reviewer: {} / {} · {}",
                result.decision.lead,
                actual.display_name,
                provider,
                model
                    .map(|m| m.display_name)
                    .unwrap_or_else(|| "default model".into()),
                if review.success { "done" } else { "failed" },
            );
        } else {
            self.reviewer_model = None;
            self.activity = format!(
                "Primary: {} / {} · done  │  Reviewer: skipped by policy",
                result.decision.lead, actual.display_name
            );
        }
        self.status = if review_failed {
            "primary complete · review failed"
        } else {
            "request complete"
        }
        .into();
        self.record_turn(input, images, first_entry);
        self.prewarm_session(self.session_selection);
    }

    /// A completed turn often carries a model but no quota sample. Keep the
    /// latest account snapshot until the provider reports another one; absence
    /// from this turn is not a new report that the account quota is unknown.
    fn update_run_quota(&mut self, output: &crate::AgentOutput) {
        let reported = extract_quota(output);
        let current = self.quota.entry(output.provider).or_default();
        if reported.model.is_some() {
            current.model = reported.model;
        }
        if !reported.quota_windows.is_empty() {
            current.quota_windows = reported.quota_windows;
        }
    }

    /// Moves the turn that just finished out of the screen and into the
    /// conversation, then writes the conversation down.
    ///
    /// The runs are taken from the transcript rather than rebuilt from the
    /// provider's output: the tree the user watched being drawn — its tools, its
    /// sub-agents, its tokens — *is* the turn, and a restored conversation should
    /// show the same one rather than a summary of it.
    pub(super) fn record_turn(
        &mut self,
        input: String,
        images: &[crate::provider::ImageAttachment],
        first_entry: usize,
    ) {
        let runs = self.entries[first_entry.min(self.entries.len())..]
            .iter()
            .filter_map(|entry| match entry {
                Entry::Run(run) => Some((**run).clone()),
                Entry::User { .. } | Entry::Status(_) => None,
            })
            .collect::<Vec<_>>();
        // When the prompt this turn answers was sent, taken from the entry that
        // recorded it rather than from the clock here: this runs when the turn
        // *finished*, which for a long one is minutes later and a different
        // answer to the question the transcript is asking.
        let prompt = self.entries[..first_entry.min(self.entries.len())]
            .iter()
            .rposition(|entry| matches!(entry, Entry::User { .. }));
        let at = prompt.and_then(|index| match &self.entries[index] {
            Entry::User { at, .. } => *at,
            _ => None,
        });
        let index = self.conversation.turns.len();
        let mut turn = Turn::sent(input, runs, at);
        turn.images = images.to_vec();
        turn.changes = self.changed.take();
        self.conversation.record(turn);
        // Tell the prompt which turn it started. Nothing else can work this out
        // afterwards: a prompt whose turn failed leaves an entry with no turn
        // behind it, so counting prompts and counting turns give different
        // answers the moment anything goes wrong. `/fork` needs the right one.
        if let Some(Entry::User { turn, .. }) = prompt.map(|index| &mut self.entries[index]) {
            *turn = Some(index);
        }
        self.save_conversation();
        self.session_selection = self
            .conversation
            .providers()
            .iter()
            .position(|provider| Some(*provider) == self.conversation.last_provider())
            .unwrap_or_default();
    }

    /// Persists the conversation. A failure to write is reported once, in the
    /// transcript, rather than swallowed: a user who thinks a conversation is
    /// being saved and finds later that it was not has been lied to.
    pub(super) fn save_conversation(&mut self) {
        if self.conversation.is_empty() {
            return;
        }
        if let Err(error) = self.orchestrator.save_conversation(&self.conversation) {
            self.status_card(
                "Conversation not saved",
                format!("This conversation cannot be resumed later: {error:#}"),
            );
        }
    }

    /// Records the provider-native session the finished run belongs to, so the
    /// conversation knows what there is to resume. A provider that never reported
    /// one leaves it unset, and the conversation is replayed to it next time.
    pub(super) fn name_session(&mut self, role: RunRole, session_id: Option<String>) {
        let Some(session_id) = session_id else { return };
        let entry = self
            .active_run
            .as_ref()
            .and_then(|run| run.entry(role))
            .or_else(|| {
                self.entries
                    .iter()
                    .rposition(|entry| matches!(entry, Entry::Run(run) if run.role == role))
            });
        if let Some(Entry::Run(run)) = entry.and_then(|entry| self.entries.get_mut(entry)) {
            run.session_id = Some(session_id);
        }
    }

    /// Record the model a finished run actually used, when the provider only
    /// revealed it in its final report.
    pub(super) fn retitle_run(&mut self, role: RunRole, model: &ModelIdentity) {
        let entry = self.active_run.as_ref().and_then(|run| run.entry(role));
        // `active_run` is cleared before this point on the normal path, so fall
        // back to the last run of that role in the transcript.
        let entry = entry.or_else(|| {
            self.entries
                .iter()
                .rposition(|entry| matches!(entry, Entry::Run(run) if run.role == role))
        });
        if let Some(Entry::Run(run)) = entry.and_then(|entry| self.entries.get_mut(entry))
            && run.root.model.is_none()
        {
            run.root.model = Some(model.clone());
        }
    }

    pub(super) async fn wait_for_chat(
        &mut self,
        input: String,
        images: &[crate::provider::ImageAttachment],
        screen: &mut dyn Screen,
    ) -> Result<ChatWait> {
        let mut conversation = self.conversation.clone();
        let mut prompt = input.clone();
        loop {
            let first_entry = self.entries.len();
            conversation.approval = self.conversation.approval;
            match self
                .wait_for_chat_attempt(&conversation, &prompt, images, screen)
                .await?
            {
                outcome @ (ChatWait::Finished(_) | ChatWait::Cancelled | ChatWait::Handoff(_)) => {
                    return Ok(outcome);
                }
                ChatWait::Restart => {
                    // Preserve the interrupted provider session and its work in
                    // the request snapshot. It is still one user turn on screen.
                    let runs = self.entries[first_entry..]
                        .iter()
                        .filter_map(|entry| match entry {
                            Entry::Run(run) => Some((**run).clone()),
                            _ => None,
                        })
                        .collect();
                    // Current attachments stay on the pending request; adding them
                    // to this ephemeral replay snapshot would send them twice.
                    conversation.record(Turn::new(prompt, runs));
                    prompt = format!(
                        "Continue this task under the newly selected approval mode: {input}\n\n\
                         The previous attempt was interrupted to change modes. Inspect the \
                         current state and continue from work already done; do not repeat completed actions."
                    );
                    self.status_card(
                        "Approval mode changed",
                        format!(
                            "Stopped the previous request. Continuing in {}.",
                            self.conversation.approval.label()
                        ),
                    );
                }
            }
        }
    }

    async fn wait_for_chat_attempt(
        &mut self,
        conversation: &Conversation,
        input: &str,
        images: &[crate::provider::ImageAttachment],
        screen: &mut dyn Screen,
    ) -> Result<ChatWait> {
        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        let (interaction_tx, interaction_rx) = mpsc::unbounded_channel();
        self.interaction_responses = Some(interaction_tx);
        let request = self.orchestrator.chat(
            ChatRequest::new(conversation, input)
                .images(images)
                .narrated(progress_tx)
                .interactive(Arc::new(tokio::sync::Mutex::new(interaction_rx))),
        );
        tokio::pin!(request);
        self.active_run = Some(ActiveRun::new());
        // 100ms whatever the user's animation setting is: this tick is also how
        // Esc is heard. What the setting changes is how many ticks pass before
        // anything is redrawn — see `repaint_every`.
        let mut ticker = tokio::time::interval(Duration::from_millis(100));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut ticks = 0u32;

        loop {
            tokio::select! {
                result = &mut request => {
                    // The turn is over, but its last events may still be in
                    // flight behind it — including the one that marks each run
                    // finished. Dropping those would leave the transcript
                    // spinning forever on an agent that already answered.
                    // Every sender is gone once the request returns, so this
                    // drains and ends rather than blocking.
                    while let Some(progress) = progress_rx.recv().await {
                        self.progress(progress);
                    }
                    if result.is_err() {
                        self.cancel_active_runs();
                    }
                    self.active_run = None;
                    self.interaction_dialog = None;
                    self.interaction_responses = None;
                    return Ok(ChatWait::Finished(Box::new(result)));
                }
                Some(progress) = progress_rx.recv() => {
                    // A busy agent narrates far faster than a terminal can
                    // usefully repaint, so the queue is drained and drawn once
                    // rather than redrawn per token.
                    self.progress(progress);
                    while let Ok(progress) = progress_rx.try_recv() {
                        self.progress(progress);
                    }
                    screen.render(&mut |frame| self.draw(frame))?;
                }
                _ = ticker.tick() => {
                    let input = self.running_cancel_requested(screen).await?;
                    if !matches!(input, RunningInput::Continue) {
                        let handoff = match input {
                            RunningInput::Handoff(index) => self.provider_sessions().get(index).cloned(),
                            _ => None,
                        };
                        if matches!(input, RunningInput::Handoff(_)) && handoff.is_none() {
                            continue;
                        }
                        // Reject an unavailable native route before stopping its
                        // streaming writer. The request can still finish in Ducky.
                        if let Some(target) = &handoff && let Some(error) = self.native_session_error(target) {
                            self.status_card("Provider session unavailable", error);
                            continue;
                        }
                        self.cancel_active_runs();
                        self.active_run = None;
                        self.interaction_dialog = None;
                        self.interaction_responses = None;
                        return Ok(match input {
                            RunningInput::Restart => ChatWait::Restart,
                            RunningInput::Handoff(_) => ChatWait::Handoff(handoff.expect("validated session")),
                            RunningInput::Cancel => ChatWait::Cancelled,
                            RunningInput::Continue => unreachable!("handled above"),
                        });
                    }
                    // Redrawn even with nothing new, so spinners and the
                    // elapsed clocks on running agents keep moving — unless
                    // nothing is moving, in which case repainting a whole
                    // transcript ten times a second is work for a frame that
                    // would be identical, and noise for anything reading it out.
                    ticks += 1;
                    if ticks.is_multiple_of(self.repaint_every()) {
                        screen.render(&mut |frame| self.draw(frame))?;
                    }
                }
            }
        }
    }

    /// The normalized stream is authoritative when it supplies usage. Raw final
    /// logs are a fallback for providers that report no normalized token events.
    /// In particular, a resumed raw log can contain whole-thread totals.
    fn capture_unstreamed_tokens(&mut self, role: RunRole, sample: &usage::UsageSample) {
        let streamed = self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Run(run) if run.role == role => Some(run.usage()),
            _ => None,
        });
        if streamed.is_some_and(|sample| {
            sample.input_tokens > 0 || sample.cache_tokens > 0 || sample.output_tokens > 0
        }) {
            return;
        }
        self.session_input_tokens = self
            .session_input_tokens
            .saturating_add(sample.input_tokens)
            .saturating_add(sample.cache_tokens);
        self.session_output_tokens = self
            .session_output_tokens
            .saturating_add(sample.output_tokens);
    }

    /// Fold one thing that happened into the transcript.
    pub(super) fn progress(&mut self, progress: ChatProgress) {
        match progress {
            ChatProgress::Routing => {
                if let Some(active) = self.active_run.as_mut() {
                    active.phase(RunPhase::Routing);
                }
                self.activity = "Primary: selecting provider/model  ·  Sub-agents: pending".into();
            }
            ChatProgress::RunStarting {
                role,
                provider,
                model,
                reviewer,
            } => {
                self.entries.push(Entry::Run(Box::new(AgentRun::new(
                    role,
                    provider,
                    Some(model.clone()),
                ))));
                let entry = self.entries.len() - 1;
                if let Some(active) = self.active_run.as_mut() {
                    active.track(role, entry);
                    active.phase(RunPhase::Working {
                        role,
                        provider,
                        model: model.display_name.clone(),
                        reviewer,
                    });
                }
                self.refresh_working_activity();
                if role == RunRole::Primary {
                    self.active_provider = Some(provider);
                    self.active_model = Some(model);
                } else {
                    self.reviewer_model = Some(model);
                }
            }
            ChatProgress::Event { role, event } => {
                // The request has to be recorded on the run before it can be
                // answered, so the event is folded in first; the dialog — or the
                // auto-answer that stands in for it when the live approval mode
                // already covers the ask — comes after.
                let request = match &event {
                    RunEvent::InteractionRequested { request, .. } => Some(request.clone()),
                    _ => None,
                };
                if let Some(entry) = self.active_run.as_ref().and_then(|run| run.entry(role))
                    && let Some(Entry::Run(run)) = self.entries.get_mut(entry)
                {
                    let usage_event = matches!(&event, RunEvent::Usage { .. });
                    let before = usage_event.then(|| run.usage());
                    run.apply(event);
                    let after = usage_event.then(|| run.usage());
                    if let (Some(before), Some(after)) = (before, after) {
                        self.session_input_tokens = self
                            .session_input_tokens
                            .saturating_add(after.input_tokens.saturating_sub(before.input_tokens))
                            .saturating_add(after.cache_tokens.saturating_sub(before.cache_tokens));
                        self.session_output_tokens = self.session_output_tokens.saturating_add(
                            after.output_tokens.saturating_sub(before.output_tokens),
                        );
                    }
                }
                if let Some(request) = request
                    && !self.auto_answer_interaction(role, &request)
                {
                    self.open_interaction_dialog(role, request);
                }
            }
            // The orchestrator knows a run is over whatever its provider did or
            // did not narrate, which makes this the backstop for a stream that
            // never says goodbye. A run that already reported its own ending
            // keeps that ending — including a failure, which this must never
            // overwrite with success.
            //
            // The backstop carries the adapter's outcome after its narration
            // has drained. Transports still send their own `Finished` in order
            // with the rest of their events. This is here because all of them
            // once forgot, and a
            // transcript that spins forever over finished work is too costly a
            // way to find that out again.
            ChatProgress::RunFinished { role, success } => {
                self.settle_run(role, success);
            }
            ChatProgress::FailingOver { failover } => {
                // The abandoned run stays in the transcript exactly as it died.
                // It is part of what happened, and the card beneath it says why
                // the answer arrives in another provider's voice.
                self.entries.push(Entry::Status(format!(
                    "{} is out of quota, so {} is taking over this conversation.\n{}{}",
                    provider_title(failover.from),
                    provider_title(failover.to),
                    failover.reason,
                    failover
                        .resumes_at
                        .map(|at| format!(
                            "\n{} should be available again around {}.",
                            provider_title(failover.from),
                            at.with_timezone(&chrono::Local).format("%H:%M")
                        ))
                        .unwrap_or_default(),
                )));
                self.activity = format!(
                    "Primary: {} out of quota  ·  handing over to {}",
                    failover.from, failover.to
                );
                self.status = format!("switching to {}", failover.to);
            }
            ChatProgress::ReviewerSkipped => {
                self.reviewer_model = None;
            }
        }
    }

    /// The panel must describe the provider doing the work, including after an
    /// approval unblocks it, rather than retaining the last routing/question text.
    pub(super) fn refresh_working_activity(&mut self) {
        if let Some(ActiveRun {
            phase:
                RunPhase::Working {
                    role,
                    provider,
                    model,
                    reviewer,
                },
            ..
        }) = self.active_run.as_ref()
        {
            self.activity = match role {
                RunRole::Primary => format!(
                    "Primary: {provider} / {model} · working  │  Reviewer: {}",
                    if reviewer.is_some() {
                        "scheduled"
                    } else {
                        "skipped by policy"
                    }
                ),
                RunRole::Reviewer => {
                    format!("Primary: done  │  Reviewer: {provider} / {model} · working")
                }
            };
            self.status = "provider working".into();
        }
    }

    /// Marks a run done if it never said so itself. A run that already reported
    /// its own outcome — success or failure — is left exactly as it reported it.
    pub(super) fn settle_run(&mut self, role: RunRole, success: bool) {
        let entry = self.active_run.as_ref().and_then(|run| run.entry(role));
        if let Some(Entry::Run(run)) = entry.and_then(|entry| self.entries.get_mut(entry))
            && run.state == State::Running
        {
            run.apply(RunEvent::Finished {
                success,
                exit_code: None,
            });
        }
    }

    /// Esc during a turn abandons it. The provider is killed on drop, so the
    /// agents it left running must be stopped here or they spin forever.
    pub(super) fn cancel_active_runs(&mut self) {
        let entries = self
            .active_run
            .as_ref()
            .map(|run| [run.primary, run.reviewer])
            .unwrap_or_default();
        for entry in entries.into_iter().flatten() {
            if let Some(Entry::Run(run)) = self.entries.get_mut(entry)
                && run.state == State::Running
            {
                run.apply(RunEvent::Finished {
                    success: false,
                    exit_code: None,
                });
            }
        }
    }

    /// This is the only reader of the keyboard between the moment a turn starts
    /// and the moment it ends, so a dialog raised mid-turn has to be driven from
    /// here. `App::key` does not run again until the turn is over, and a turn
    /// blocked on an approval request never gets there on its own.
    ///
    /// The keyboard comes through the [`Screen`] seam rather than from
    /// crossterm directly, for the same reason the frames do: reading the real
    /// event queue from a test means reading the test process's own stdin,
    /// which fails with `Failed to initialize input reader` — but only when the
    /// turn is slow enough to reach a tick, so the same test passed or failed
    /// depending on the machine.
    async fn running_cancel_requested(&mut self, screen: &mut dyn Screen) -> Result<RunningInput> {
        let mut restart = false;
        for event in screen.drain_events()? {
            match event {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    self.keep_typing(key);
                    // Inspection surfaces keep their keyboard ownership during
                    // a turn, including Esc and Tab.
                    if self.interaction_dialog.is_none() {
                        if self.panel.is_some()
                            && !(key.code == KeyCode::Char('d')
                                && key.modifiers == KeyModifiers::CONTROL)
                        {
                            self.panel_key(key);
                            continue;
                        }
                        if self.diff.is_some()
                            && !(key.code == KeyCode::Char('d')
                                && key.modifiers == KeyModifiers::CONTROL)
                        {
                            self.diff_key(key);
                            continue;
                        }
                        if key.code == KeyCode::F(3) {
                            self.focus_sessions();
                            continue;
                        }
                        if key.code == KeyCode::Char('o') && key.modifiers == KeyModifiers::CONTROL
                        {
                            let sessions = self.provider_sessions();
                            let index = sessions
                                .iter()
                                .position(|session| Some(session.provider) == self.active_provider)
                                .unwrap_or_else(|| sessions.len().saturating_sub(1));
                            let input = self.running_handoff(index);
                            if !matches!(input, RunningInput::Continue) {
                                return Ok(input);
                            }
                            continue;
                        }
                        if self.composer_focus == ComposerFocus::Sessions {
                            match key.code {
                                KeyCode::Esc | KeyCode::Up => {
                                    self.composer_focus = ComposerFocus::Input;
                                    continue;
                                }
                                KeyCode::Left => {
                                    self.session_selection =
                                        self.session_selection.saturating_sub(1);
                                    continue;
                                }
                                KeyCode::Right | KeyCode::Down => {
                                    self.session_selection = (self.session_selection + 1)
                                        .min(self.provider_sessions().len().saturating_sub(1));
                                    continue;
                                }
                                KeyCode::Enter if key.modifiers.is_empty() => {
                                    let input = self.running_handoff(self.session_selection);
                                    if !matches!(input, RunningInput::Continue) {
                                        return Ok(input);
                                    }
                                    continue;
                                }
                                // Editing returns to the draft in the same keypress.
                                _ => self.composer_focus = ComposerFocus::Input,
                            }
                        }
                    }
                    if self.interaction_dialog.is_none()
                        && self.composer_focus != ComposerFocus::Queued
                        && self.dismiss_text_selection(key)
                    {
                        continue;
                    }
                    if self.interaction_dialog.is_none()
                        && self.composer_focus != ComposerFocus::Queued
                        && key.code == KeyCode::Esc
                        && !self.completions().is_empty()
                    {
                        self.dismissed_completion = Some(self.input.clone());
                        continue;
                    }
                    match running_key(
                        key,
                        self.interaction_dialog.is_some(),
                        self.composer_focus == ComposerFocus::Queued,
                    ) {
                        RunningKey::Quit => {
                            self.quit = true;
                            return Ok(RunningInput::Cancel);
                        }
                        RunningKey::Cancel => return Ok(RunningInput::Cancel),
                        // Clears the draft, or leaves if it is the second in a
                        // row — the same decision the idle reader makes, made in
                        // the same place, so the two cannot drift apart.
                        RunningKey::Interrupt => {
                            if self.ctrl_c(key) {
                                return Ok(RunningInput::Cancel);
                            }
                        }
                        RunningKey::Dialog => self.interaction_key(key),
                        RunningKey::Edit => self.edit_composer(key),
                        RunningKey::Queued => self.queued_key(key),
                        RunningKey::Queue => {
                            if let Some(index) = self.submit_running(screen).await {
                                return Ok(RunningInput::Handoff(index));
                            }
                        }
                        RunningKey::CycleApproval => {
                            self.cycle_approval();
                            // The old question belongs to the request being
                            // stopped. Later keys must not approve it under a
                            // different policy before the restart takes effect.
                            self.interaction_dialog = None;
                            restart = true;
                        }
                        RunningKey::Ignore => {}
                    }
                }
                // Pasting the next message while this turn runs is drafting it,
                // which is what every other editing key does here.
                Event::Paste(text) => self.paste_event(text),
                // The run loop redraws on every tick, so the new size reaches the
                // screen without a redraw here.
                Event::Resize(columns, rows) => self.resize((columns, rows)),
                Event::FocusGained => self.focus_gained(screen)?,
                Event::Mouse(mouse) => {
                    if let super::mouse::MouseAction::SubmitModel = self.mouse(mouse)
                        && let Some(index) = self.submit_running(screen).await
                    {
                        return Ok(RunningInput::Handoff(index));
                    }
                }
                _ => {}
            }
        }
        Ok(if restart {
            RunningInput::Restart
        } else {
            RunningInput::Continue
        })
    }

    /// Draft the next message while this turn is still working.
    ///
    /// A turn can run for minutes after an approval — the agent keeps calling
    /// tools and writing prose — and the run loop owns the keyboard for all of
    /// it. Without this a keystroke in that window is silently dropped, so the
    /// chat reads as frozen right after the user says "yes": they type a
    /// follow-up and nothing appears. These keys only shape the *next* message,
    /// so they are applied to the composer and shown at once. Submitting still
    /// waits for the turn — Enter is deliberately not one of them — so the draft
    /// is simply there, ready, when the turn ends.
    fn edit_composer(&mut self, key: KeyEvent) {
        let completions = self.completions();
        match (key.code, key.modifiers) {
            (KeyCode::Char('p'), KeyModifiers::CONTROL) => self.open_command_palette(),
            (KeyCode::F(1), _) => self.help_card(),
            (KeyCode::F(2), _) => self.cycle_tier(),
            (KeyCode::Tab, _) => self.apply_completion(&completions),
            (KeyCode::Up, _) if !completions.is_empty() => {
                self.completion = self.completion.saturating_sub(1);
                self.completion_navigated = Some(self.input.clone());
            }
            (KeyCode::Down, _) if !completions.is_empty() => {
                self.completion = (self.completion + 1).min(completions.len() - 1);
                self.completion_navigated = Some(self.input.clone());
            }
            (KeyCode::Up, modifiers) if modifiers.contains(KeyModifiers::ALT) => {
                self.focus_previous_message()
            }
            (KeyCode::Down, modifiers) if modifiers.contains(KeyModifiers::ALT) => {
                self.focus_next_message()
            }
            (KeyCode::Up, KeyModifiers::NONE) if self.is_multiline() => self.move_line_up(),
            (KeyCode::Down, KeyModifiers::NONE)
                if self
                    .input
                    .chars()
                    .skip(self.cursor)
                    .any(|character| character == '\n') =>
            {
                self.move_line_down()
            }
            (KeyCode::Down, KeyModifiers::NONE)
                if self.scroll == ScrollState::Follow && !self.provider_sessions().is_empty() =>
            {
                self.focus_sessions();
            }
            (KeyCode::Up, modifiers) => self.scroll_by_hand(self.scroll_up(
                if modifiers.contains(KeyModifiers::CONTROL) {
                    1
                } else {
                    2
                },
            )),
            (KeyCode::Down, modifiers) => self.scroll_by_hand(self.scroll_down(
                if modifiers.contains(KeyModifiers::CONTROL) {
                    1
                } else {
                    2
                },
            )),
            (KeyCode::PageUp, _) => self.scroll_by_hand(self.scroll_up(self.half_page())),
            (KeyCode::PageDown, _) => self.scroll_by_hand(self.scroll_down(self.half_page())),
            _ => {
                self.composer_key(key);
            }
        }
    }

    fn running_handoff(&mut self, index: usize) -> RunningInput {
        if self
            .provider_sessions()
            .get(index)
            .is_some_and(|session| session.native_id.is_some())
        {
            RunningInput::Handoff(index)
        } else {
            self.status_card(
                "Provider session starting",
                "The provider has not exposed a resumable session ID yet. Keep working here and try again once it has started.",
            );
            RunningInput::Continue
        }
    }

    pub(super) async fn submit_running(&mut self, screen: &mut dyn Screen) -> Option<usize> {
        let completions = self.completions();
        if !self.accept_model_completion(&completions) && self.enter_completes(&completions) {
            self.apply_completion(&completions);
            return None;
        }
        let input = self.input.trim().to_owned();
        let mut parts = input.split_whitespace();
        if matches!(parts.next(), Some("/session" | "/enter")) {
            let requested = match parts.next().map(str::parse::<ProviderId>) {
                Some(Err(_)) => {
                    self.reset_draft();
                    self.status_card("Native session", "Choose claude, codex, or mistral.");
                    return None;
                }
                Some(Ok(provider)) => Some(provider),
                None => None,
            };
            self.reset_draft();
            let sessions = self.provider_sessions();
            if let Some(index) = sessions
                .iter()
                .rposition(|session| requested.is_none_or(|provider| session.provider == provider))
            {
                if sessions[index].native_id.is_some() {
                    return Some(index);
                }
                self.status_card(
                    "Provider session starting",
                    "Waiting for the provider to report its session ID. The turn is still running.",
                );
            } else {
                self.status_card(
                    "Provider session unavailable",
                    "No matching provider session is available yet. The turn is still running.",
                );
            }
            return None;
        }
        // Inspection runs alongside the provider; new turns wait in the queue.
        if command_runs_during_turn(&input) {
            self.reset_draft();
            self.command(&input, screen).await;
        } else {
            self.queue_input();
        }
        None
    }

    /// Send the drafted message anyway, mid-turn, by queueing it. A turn owns
    /// the provider for its whole length, so the message cannot go now — but the
    /// user pressed Enter, which is a decision to send, not to wait. It is held
    /// and dispatched the moment the current turn ends (see [`App::send_queued`]),
    /// in the order the user pressed Enter. An empty draft queues nothing.
    fn queue_input(&mut self) {
        let message = self.input.trim().to_owned();
        if message.is_empty() {
            return;
        }
        self.queued.push(Pending::queued(message));
        self.reset_draft();
    }
}

/// What a keypress means while a turn is running.
#[derive(Debug, PartialEq, Eq)]
enum RunningKey {
    Quit,
    Cancel,
    Dialog,
    /// Ctrl+C, with nothing modal in front of it: clear the draft, or leave if
    /// it is the second one in a row.
    Interrupt,
    Edit,
    Queue,
    /// The queued strip has focus, or is being asked for it.
    Queued,
    /// Shift+Tab keeps its normal meaning while a provider is running.
    CycleApproval,
    Ignore,
}

/// Split out from [`App::running_cancel_requested`] so the routing can be
/// decided in one place, and read in one place, rather than inline in a `match`
/// arm halfway down a run loop.
fn running_key(key: KeyEvent, dialog_open: bool, queue_focused: bool) -> RunningKey {
    // Ctrl+D outranks the dialog, exactly as Ctrl+C used to: a modal must never
    // be able to trap the user. Ctrl+C clears the draft now, so stopping a turn
    // and abandoning Ducky are no longer neighbouring keys.
    if key.code == KeyCode::Char('d') && key.modifiers == KeyModifiers::CONTROL {
        return RunningKey::Quit;
    }
    // Shift+Tab outranks the dialog. The dialog is exactly where a user reaches
    // for it — they are looking at "Approve tool call?" and decide they would
    // rather stop being asked — and giving the key to the dialog instead spent it
    // moving the highlight between Approve and Decline, which ←/→ already does.
    // The mode never changed, so the next call asked again and the switch looked
    // ignored. The run loop now restarts the request under the new mode.
    if key.code == KeyCode::BackTab
        || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT))
    {
        return RunningKey::CycleApproval;
    }
    if dialog_open {
        return RunningKey::Dialog;
    }
    // A message is nearly always queued while a turn runs, so this is the reader
    // that has to be able to drive the strip. Once focused it owns every key,
    // including Esc — which leaves the strip rather than cancelling the turn, as
    // it does for the session strip.
    if queue_focused || (key.code == KeyCode::Char('q') && key.modifiers == KeyModifiers::CONTROL) {
        return RunningKey::Queued;
    }
    if key.code == KeyCode::Esc {
        return RunningKey::Cancel;
    }
    // Below the dialog and the strip, which both still own it: Ctrl+C clears the
    // draft, and neither of those is one. A second press leaves — see
    // [`App::ctrl_c`], which is where that is decided for both readers.
    if super::is_ctrl_c(key) {
        return RunningKey::Interrupt;
    }
    // Enter sends — but a turn is in flight, so the message is queued and goes
    // out the moment this turn ends rather than starting a second one on top of
    // it. A *modified* Enter is a newline in the draft, so it is not a send.
    // Everything else that shapes the message drafts it live; keys that are
    // neither (the arrows that scroll, function keys) wait for the turn.
    if key.code == KeyCode::Enter
        && !key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL)
    {
        return RunningKey::Queue;
    }
    match key.code {
        KeyCode::Enter
        | KeyCode::Char(_)
        | KeyCode::Backspace
        | KeyCode::Delete
        | KeyCode::Left
        | KeyCode::Right
        | KeyCode::Home
        | KeyCode::End
        | KeyCode::Up
        | KeyCode::Down
        | KeyCode::PageUp
        | KeyCode::PageDown
        | KeyCode::Tab
        | KeyCode::F(_) => RunningKey::Edit,
        _ => RunningKey::Ignore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// The regression: a turn blocked on an approval is still a running turn, so
    /// this reader is the only thing holding the keyboard. It used to drop every
    /// key but Esc and Ctrl+C, which left the dialog on screen and unanswerable.
    #[test]
    fn an_open_dialog_gets_the_keys_that_answer_it() {
        for code in [
            KeyCode::Char('y'),
            KeyCode::Char('n'),
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Char(' '),
            KeyCode::Enter,
        ] {
            assert_eq!(running_key(press(code), true, false), RunningKey::Dialog);
        }
    }

    /// Esc is overloaded: it cancels the turn, but only when there is no dialog
    /// asking a question. With one open it is that question's answer — declining
    /// the command must not also kill the turn that asked.
    #[test]
    fn esc_declines_a_dialog_but_cancels_a_bare_turn() {
        assert_eq!(
            running_key(press(KeyCode::Esc), true, false),
            RunningKey::Dialog
        );
        assert_eq!(
            running_key(press(KeyCode::Esc), false, false),
            RunningKey::Cancel
        );
    }

    /// Ctrl+D outranks the dialog: a modal must never be able to trap the user.
    /// This was Ctrl+C's job until it was given the composer to clear.
    #[test]
    fn ctrl_d_quits_even_with_a_dialog_open() {
        let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(running_key(ctrl_d, true, false), RunningKey::Quit);
        assert_eq!(running_key(ctrl_d, false, false), RunningKey::Quit);
    }

    /// Ctrl+C stops the turn's neighbour from being "throw the draft away and
    /// leave": one press clears the draft, and only a second one in a row is an
    /// exit. What it must never be is a single-key exit sitting beside Esc.
    #[test]
    fn ctrl_c_interrupts_rather_than_quitting_outright() {
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(
            running_key(ctrl_c, false, false),
            RunningKey::Interrupt,
            "one Ctrl+C clears the draft; App::ctrl_c decides what a second means"
        );
        assert_eq!(
            running_key(ctrl_c, true, false),
            RunningKey::Dialog,
            "a dialog still owns the keyboard while it is open"
        );
        assert_eq!(
            running_key(ctrl_c, false, true),
            RunningKey::Queued,
            "and so does the queued strip, once it has focus"
        );
    }

    /// A message is nearly always queued *during* a turn, so this reader is the
    /// one that has to drive the strip. If only the idle reader could, the strip
    /// would be unreachable at the one moment it has anything in it.
    #[test]
    fn the_queued_strip_is_reachable_and_drivable_mid_turn() {
        let ctrl_q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
        assert_eq!(running_key(ctrl_q, false, false), RunningKey::Queued);

        for code in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Backspace,
            KeyCode::Enter,
        ] {
            assert_eq!(
                running_key(press(code), false, true),
                RunningKey::Queued,
                "{code:?} belongs to the strip while it has focus"
            );
        }
    }

    /// Esc leaves the strip rather than cancelling the turn, the same as it does
    /// for the session strip: a key meaning "put this list down" must not also
    /// kill the run behind it.
    #[test]
    fn esc_leaves_the_queued_strip_rather_than_cancelling() {
        assert_eq!(
            running_key(press(KeyCode::Esc), false, true),
            RunningKey::Queued
        );
        assert_eq!(
            running_key(press(KeyCode::Esc), false, false),
            RunningKey::Cancel,
            "and still cancels when the strip is not holding it"
        );
    }

    /// The strip is not a modal: the dialog asking a question and the way out
    /// both still outrank it.
    #[test]
    fn the_queued_strip_never_traps_the_user() {
        let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(running_key(ctrl_d, false, true), RunningKey::Quit);
        assert_eq!(
            running_key(press(KeyCode::Char('y')), true, true),
            RunningKey::Dialog
        );
    }

    /// A modified Enter adds a line to the draft; only a bare one sends it.
    #[test]
    fn a_modified_enter_drafts_a_newline_instead_of_queueing() {
        for modifiers in [
            KeyModifiers::SHIFT,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL,
        ] {
            assert_eq!(
                running_key(KeyEvent::new(KeyCode::Enter, modifiers), false, false),
                RunningKey::Edit,
                "{modifiers:?}+Enter is a newline"
            );
        }
        assert_eq!(
            running_key(press(KeyCode::Enter), false, false),
            RunningKey::Queue
        );
    }

    /// Typing while a turn runs and nothing is asking drafts the next message
    /// rather than being dropped: a turn can work for minutes after an approval,
    /// and a composer that silently swallows every key in that window reads as a
    /// frozen chat.
    #[test]
    fn typing_while_a_turn_runs_drafts_the_next_message() {
        for code in [
            KeyCode::Char('y'),
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Home,
            KeyCode::End,
        ] {
            assert_eq!(running_key(press(code), false, false), RunningKey::Edit);
        }
    }

    /// Shift+Tab keeps cycling approval while a provider works, just as it
    /// does in the idle composer.
    #[test]
    fn shift_tab_cycles_approval_while_a_turn_runs() {
        assert_eq!(
            running_key(press(KeyCode::BackTab), false, false),
            RunningKey::CycleApproval
        );
        let shifted_tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT);
        assert_eq!(
            running_key(shifted_tab, false, false),
            RunningKey::CycleApproval
        );
    }

    /// Enter mid-turn sends — but a turn already owns the provider, so the
    /// message is queued rather than starting a second turn on top of the first.
    /// It goes out on its own when this turn ends.
    #[test]
    fn enter_queues_the_message_while_a_turn_runs() {
        assert_eq!(
            running_key(press(KeyCode::Enter), false, false),
            RunningKey::Queue
        );
    }

    /// With a dialog open, the same keys answer the dialog instead of drafting:
    /// the question in front of the user outranks the message they might type
    /// next.
    #[test]
    fn a_dialog_outranks_the_draft() {
        assert_eq!(
            running_key(press(KeyCode::Char('y')), true, false),
            RunningKey::Dialog
        );
    }

    /// Each run in flight is folded into its own place in the transcript, so the
    /// reviewer's narration can never be appended to the primary's answer.
    #[test]
    fn each_role_streams_into_its_own_entry() {
        let mut run = ActiveRun::new();
        run.track(RunRole::Primary, 4);
        run.track(RunRole::Reviewer, 5);
        assert_eq!(run.entry(RunRole::Primary), Some(4));
        assert_eq!(run.entry(RunRole::Reviewer), Some(5));
    }
}
