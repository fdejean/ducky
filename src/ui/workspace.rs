//! Session checkout creation and the modal choice made when resuming one.

use super::*;

pub(super) struct WorkspaceDialog {
    pub conversation: Conversation,
    pub selection: usize,
    pub error: Option<String>,
}

impl App<'_> {
    /// Gives the session its checkout: a worktree, once the user has vouched for
    /// the directory it is made from.
    ///
    /// Consent first. A worktree is a branch and a checkout written into the
    /// repository's `.git`, and whether Ducky may work in this repository at
    /// all is exactly what the startup question asks — so the question is put
    /// before anything is written, not after. It used to be the other way
    /// round: the worktree was made, *then* the dialog asked about it, under a
    /// path the user had never typed; and a "no" left the worktree behind.
    /// `answer_trust` comes back here once the answer is yes.
    pub(super) async fn prepare_workspace(&mut self) {
        if self.workspace_ready {
            return;
        }
        if !self.worktrees {
            self.workspace_ready = true;
            self.check_workspace_trust();
            return;
        }
        if self.workspace_trust_required && self.workspace_consent().is_none() {
            // Asks, unless the answer was already no — in which case nothing is
            // created, and a prompt sent here is turned away by `send`.
            self.check_workspace_trust();
            return;
        }
        self.workspace_ready = true;
        match crate::worktree::prepare_session(
            &self.cwd,
            &self.conversation.id,
            self.orchestrator.config().interface.worktree_base,
        )
        .await
        {
            Ok(Some(tree)) => {
                self.cwd = tree.path.clone();
                self.conversation.cwd = self.cwd.clone();
                self.status_card(
                    "Session worktree",
                    format!(
                        "Branch: {}\nWorktree: {}\nWorktree based on {}. Uncommitted edits stay in your original checkout.",
                        tree.branch,
                        tree.path
                            .strip_prefix(&tree.original_directory)
                            .unwrap_or(&tree.path)
                            .display(),
                        tree.base
                    ),
                );
                self.conversation.worktree = Some(tree);
                // Even an empty session owns a checkout and must be resumable.
                if let Err(error) = self.orchestrator.save_conversation(&self.conversation) {
                    self.status_card(
                        "Session not saved",
                        format!("Could not save its worktree: {error:#}"),
                    );
                }
            }
            Ok(None) => self.status_card(
                "Working in the project directory",
                "This directory has no Git repository. A session worktree could not be created.",
            ),
            Err(error) => self.status_card(
                "Worktree unavailable",
                format!("Working in {} instead.\n{error:#}", self.cwd.display()),
            ),
        }
        self.check_workspace_trust();
    }

    /// Lets go of a checkout this session made and never used.
    ///
    /// A Ducky opened and closed is not a conversation, and the worktree and
    /// branch made for it are not worth keeping — one of each per launch was
    /// how a repository filled up with `ducky/` branches nobody remembered.
    /// Only a checkout exactly as it was made goes (see
    /// [`crate::worktree::discard_session`]); one somebody edited in by hand
    /// is kept, and stays resumable. The conversation goes with the worktree,
    /// since the worktree was its only reason to be stored.
    pub(super) async fn discard_unused_worktree(&mut self) {
        if !self.conversation.is_empty() {
            return;
        }
        let Some(tree) = self.conversation.worktree.clone() else {
            return;
        };
        match crate::worktree::discard_session(&tree).await {
            Ok(true) => {
                self.conversation.worktree = None;
                self.conversation.cwd = tree.original_directory;
                self.cwd = self.conversation.cwd.clone();
                if let Err(error) = self.orchestrator.forget_conversation(&self.conversation.id) {
                    self.status_card(
                        "Session not forgotten",
                        format!("Its worktree is gone, but the record stayed: {error:#}"),
                    );
                }
            }
            Ok(false) => {}
            Err(error) => self.status_card(
                "Worktree kept",
                format!(
                    "Could not remove the unused session worktree {}: {error:#}",
                    tree.path.display()
                ),
            ),
        }
    }

    pub(super) async fn workspace_key(&mut self, key: KeyEvent) {
        let Some(dialog) = self.workspace_dialog.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => {
                self.workspace_dialog = None;
                self.status = "resume cancelled".into();
            }
            KeyCode::Up | KeyCode::BackTab => dialog.selection = (dialog.selection + 2) % 3,
            KeyCode::Down | KeyCode::Tab => dialog.selection = (dialog.selection + 1) % 3,
            KeyCode::Enter => {
                let Some(mut dialog) = self.workspace_dialog.take() else {
                    return;
                };
                if dialog.selection == 2 {
                    self.status = "resume cancelled".into();
                    return;
                }
                let Some(tree) = &dialog.conversation.worktree else {
                    return;
                };
                let directory = if dialog.selection == 0 {
                    &tree.path
                } else {
                    &tree.original_directory
                };
                if !directory.is_dir() {
                    dialog.error = Some(format!(
                        "Directory unavailable: {}. Choose another location or cancel.",
                        directory.display()
                    ));
                    self.workspace_dialog = Some(dialog);
                    return;
                }
                dialog.conversation.cwd = directory.clone();
                self.apply_restored_conversation(dialog.conversation).await;
                if let Err(error) = self.orchestrator.save_conversation(&self.conversation) {
                    self.status_card(
                        "Session not saved",
                        format!("Could not save the chosen directory: {error:#}"),
                    );
                }
            }
            _ => {}
        }
    }

    pub(super) fn draw_workspace_dialog(
        &self,
        frame: &mut Frame,
        dialog: &WorkspaceDialog,
        area: Rect,
    ) {
        let Some(tree) = &dialog.conversation.worktree else {
            return;
        };
        let mut lines = vec![
            Line::from("Where should this session continue?"),
            Line::from(""),
        ];
        for (index, label) in [
            format!("Use session worktree: {}", tree.path.display()),
            format!(
                "Use original checkout: {}",
                tree.original_directory.display()
            ),
            "Cancel".into(),
        ]
        .into_iter()
        .enumerate()
        {
            lines.push(Line::from(button(
                &format!(
                    "{} {label}",
                    if index == dialog.selection {
                        "›"
                    } else {
                        " "
                    }
                ),
                index == dialog.selection,
                theme().primary,
            )));
        }
        lines.push(Line::from(""));
        lines.push(Line::from("↑/↓ choose · Enter resume · Esc cancel"));
        if let Some(error) = &dialog.error {
            lines.push(Line::from(error.clone()));
        }
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                Block::default()
                    .title(" Resume session ")
                    .border_style(Style::default().fg(theme().primary))
                    .borders(Borders::ALL)
                    .style(Style::default().bg(theme().background).fg(theme().text)),
            ),
            area,
        );
    }
}
